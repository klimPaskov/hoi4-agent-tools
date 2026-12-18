//! Ported from `src/hoi4_agent_tools/map/relief/hydrology.ts`.
//!
//! The shared types and constants at the top were written by T4 before the port so the river and
//! terrain ports build against one contract; the synthesis follows below them.
//!
//! Hydrology on the macro grid (ADR 0056): priority-flood conditioning with a slope epsilon, D8 flow
//! and accumulation, named rivers routed as least-cost paths over the conditioned heights, an
//! accumulation network above a threshold chosen for the target density, deltas, stream-power
//! carving with floodplains, and river widths by catchment. The result is a list of macro-cell
//! rivers that `river_raster.rs` turns into the one-pixel paths of `rivers.bmp`.

// The clamps mirror the TS comparisons one for one: `f64::clamp` panics when the bounds cross.
#![allow(clippy::manual_clamp)]

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::geography::{RasterGrid, ResolvedGeography, ResolvedRiver, ResolvedRiverEnd, RowStrip, fill_area_strip, typed_fill};
use super::grid::{LAKE, LAND, MinHeap, NEIGHBOUR_DX, NEIGHBOUR_DY, NEIGHBOUR_LENGTH, SEA};
use super::macro_relief::{LAND_FLOOR, MacroRelief};
use super::math::{clamp, hash01, js_round, log2_approx, noise2, seed_from_string, smoothstep, to_uint8};
use crate::model::MapError;
use crate::parse::text::{js_number, json_number};

/// Share of land pixels the river network should cover by default (vanilla: 2.28%).
pub const DEFAULT_RIVER_DENSITY: f64 = 0.02;
/// The most river pixels a map may carry: long networks slow the game.
pub const RIVER_PIXEL_CAP: usize = 130_000;
/// Pixels written per macro cell of river, on average (orthogonal paths: between 2 and 4).
const PIXELS_PER_CELL: f64 = 2.7;
/// A river may climb at most this much (map height units) along its route.
pub const MAXIMUM_RIVER_CLIMB: f64 = 22.0;

/// `RiverMouthKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiverMouthKind {
    Sea,
    Lake,
    Edge,
    River,
}

/// `MacroRiver['junction']`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiverJunctionKind {
    None,
    Tributary,
    Distributary,
}

/// One river as a chain of macro cells from the source to the last land cell (`MacroRiver`).
#[derive(Debug, Clone, PartialEq)]
pub struct MacroRiver {
    /// Geography id, or `stream:<n>` for the accumulation network.
    pub id: String,
    pub name: Option<String>,
    pub named: bool,
    /// Cells from source to mouth; indices into the macro grid.
    pub cells: Vec<i32>,
    /// Index into the river list of the river this one joins or branches from, or -1.
    pub parent: i32,
    /// Cell of the parent river where it joins (a tributary) or branches (a distributary).
    pub join_cell: i32,
    pub junction: RiverJunctionKind,
    /// Declared size 1..5 (0 for the accumulation network).
    pub size: f64,
    pub ends_in: RiverMouthKind,
    /// Rain-weighted catchment at every cell.
    pub catchment: Vec<f32>,
    /// Width index 3..11 at every cell; never narrower downstream.
    pub width: Vec<u8>,
    /// 1 for a headwater, one more than the highest tributary otherwise.
    pub order: u32,
    /// Total height the route climbs, in map values.
    pub climb: f64,
}

/// `HydrologyNote['severity']`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HydrologySeverity {
    Error,
    Warning,
    Info,
}

/// `HydrologyNote`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HydrologyNote {
    pub code: String,
    /// `error` only with `collect_unreachable`.
    pub severity: HydrologySeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// `HydrologyResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct HydrologyResult {
    /// Macro heights after carving.
    pub heights: Vec<f32>,
    /// Parents come before the rivers that join them.
    pub rivers: Vec<MacroRiver>,
    /// 0 to 255: how deeply a macro cell was carved into a valley or floodplain.
    pub valley: Vec<u8>,
    /// Estimated river pixels at full resolution.
    pub estimated_pixels: f64,
    pub notes: Vec<HydrologyNote>,
}

// ---------------------------------------------------------------------------------------------
// Synthesis

/// `HydrologyInput`. The TS `signal` is dropped: the engine has its own cancellation.
#[derive(Debug, Clone, Copy)]
pub struct HydrologyInput<'a> {
    pub geography: &'a ResolvedGeography,
    /// The TS field `macro` (a reserved word in Rust).
    pub macro_relief: &'a MacroRelief,
    pub seed: f64,
    /// Share of land pixels the network covers; default `DEFAULT_RIVER_DENSITY`.
    pub density: Option<f64>,
    /// Largest number of unnamed river systems; absent keeps every system the density allows.
    pub count: Option<f64>,
    /// Rain per macro cell, a multiplier of one; later stages supply a rain-shadow field. A cell
    /// the slice does not reach reads as NaN, as an out-of-range typed-array read does in TS.
    pub rainfall: Option<&'a [f32]>,
    /// Number of land pixels at full resolution.
    pub land_pixels: f64,
    /// Report rivers that cannot reach their mouths as one `MAP_RIVER_UNREACHABLE_MOUTH` error note
    /// and carry on with the rest, instead of failing. Only the synthesis check sets it, so it can
    /// report later problems of the same model together; a write still stops at the first failure.
    pub collect_unreachable: bool,
}

const UNREACHABLE_MOUTH: &str = "MAP_RIVER_UNREACHABLE_MOUTH";

/// `Math.min` of two numbers: NaN wins, and -0 is below +0.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() { a } else { b }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `Math.max` of two numbers: NaN wins, and +0 is above -0.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_positive() { a } else { b }
    } else if a > b {
        a
    } else {
        b
    }
}

/// JS `a < b` on strings: UTF-16 code-unit order.
fn js_less(a: &str, b: &str) -> bool {
    a.encode_utf16().lt(b.encode_utf16())
}

/// A numeric comparator result as an ordering; zero and NaN (falsy in `a - b || tie`) fall through to `tie`.
fn numeric_or(difference: f64, tie: impl FnOnce() -> Ordering) -> Ordering {
    if difference > 0.0 {
        Ordering::Greater
    } else if difference < 0.0 {
        Ordering::Less
    } else {
        tie()
    }
}

fn note(code: &str, severity: HydrologySeverity, message: String, details: Value) -> HydrologyNote {
    HydrologyNote { code: code.to_string(), severity, message, details: Some(details) }
}

/// The in-bounds neighbour `n` of `(x, y)`, or `None` past the map edge.
fn neighbour(x: i64, y: i64, n: usize, mw: usize, mh: usize) -> Option<usize> {
    let nx = x + i64::from(NEIGHBOUR_DX[n]);
    let ny = y + i64::from(NEIGHBOUR_DY[n]);
    if nx < 0 || ny < 0 || nx >= mw as i64 || ny >= mh as i64 { None } else { Some(ny as usize * mw + nx as usize) }
}

/// Column and row of a cell.
fn xy(cell: usize, mw: usize) -> (i64, i64) {
    ((cell % mw) as i64, (cell / mw) as i64)
}

/// `Flood`.
#[derive(Debug, Clone)]
struct Flood {
    filled: Vec<f32>,
    /// Receiving cell of every land cell; -1 for an outlet (water, the map edge or a sink).
    receiver: Vec<i32>,
    /// Cells in the order the flood reached them: receivers before the cells they drain.
    order: Vec<i32>,
    count: usize,
}

/// Rise per cell of the conditioned surface inside depressions and flats: a small base plus a hashed
/// share, so flat ground drains along an irregular tree instead of straight lines to the nearest outlet.
fn slope(cell: usize) -> f64 {
    let mixed = ((cell as i32) ^ 0x2545_f491).wrapping_mul(0x9e37_79b1_u32 as i32) as u32;
    0.002 + 0.05 * (f64::from(mixed ^ (mixed >> 15)) / 4_294_967_296.0)
}

fn is_land_cell(kind: &[u8], cell: usize) -> bool {
    kind.get(cell) == Some(&LAND)
}

fn priority_flood(height: &[f32], kind: &[u8], mw: usize, mh: usize, sinks: Option<&[u8]>, heap: &mut MinHeap) -> Flood {
    let total = mw * mh;
    let mut filled = vec![0.0_f32; total];
    let mut receiver = vec![-1_i32; total];
    let mut order = vec![0_i32; total];
    let mut seen = vec![0_u8; total];
    heap.clear();
    for cell in 0..total {
        if !is_land_cell(kind, cell) {
            continue;
        }
        let (x, y) = xy(cell, mw);
        let mut outlet = sinks.is_some_and(|sinks| sinks.get(cell) == Some(&1));
        if !outlet {
            outlet = (0..8).any(|n| neighbour(x, y, n, mw, mh).is_none_or(|next| !is_land_cell(kind, next)));
        }
        if !outlet {
            continue;
        }
        seen[cell] = 1;
        filled[cell] = height[cell];
        heap.push(f64::from(filled[cell]), cell as i32);
    }
    let mut count = 0;
    while !heap.is_empty() {
        let cell = heap.pop() as usize;
        order[count] = cell as i32;
        count += 1;
        let (x, y) = xy(cell, mw);
        let level = f64::from(filled[cell]);
        for n in 0..8 {
            let Some(next) = neighbour(x, y, n, mw, mh) else { continue };
            if seen[next] == 1 || !is_land_cell(kind, next) {
                continue;
            }
            seen[next] = 1;
            receiver[next] = cell as i32;
            let value = f64::from(height[next]);
            let rise = level + slope(next);
            filled[next] = (if value > rise { value } else { rise }) as f32;
            heap.push(f64::from(filled[next]), next as i32);
        }
    }
    Flood { filled, receiver, order, count }
}

fn accumulate(flood: &Flood, rain: &[f32], kind: &[u8]) -> Vec<f32> {
    let mut acc: Vec<f32> = (0..rain.len()).map(|cell| if is_land_cell(kind, cell) { rain[cell] } else { 0.0 }).collect();
    for index in (0..flood.count).rev() {
        let cell = flood.order[index] as usize;
        let receiver = flood.receiver[cell];
        if receiver >= 0 {
            let receiver = receiver as usize;
            acc[receiver] = (f64::from(acc[receiver]) + f64::from(acc[cell])) as f32;
        }
    }
    acc
}

// ---------------------------------------------------------------------------------------------
// Routing of named rivers

/// A direction a route should keep to: stepping against it costs `weight` per cell.
#[derive(Debug, Clone, Copy)]
struct Bias {
    dx: f64,
    dy: f64,
    weight: f64,
}

/// A test for goal cells; it returns the neighbour that made the cell a goal (or -1).
type GoalTest<'t> = &'t dyn Fn(usize) -> Option<i32>;

struct RouteSpec<'t> {
    start: usize,
    /// A goal cell, with a heuristic toward it.
    goal_cell: Option<usize>,
    /// Alternatively, a test for goal cells; `joined` reports the neighbour that made it a goal.
    goal_test: Option<GoalTest<'t>>,
    bias: Option<Bias>,
    limit: Option<usize>,
}

impl RouteSpec<'_> {
    fn goal(start: usize, goal: usize) -> Self {
        RouteSpec { start, goal_cell: Some(goal), goal_test: None, bias: None, limit: None }
    }
}

struct Routed {
    cells: Vec<i32>,
    joined: i32,
}

/// `createRouter`: the cheapest route from `start` to a goal cell. Occupied cells are never
/// entered; cells next to an occupied cell cost more (they are entered only near the start or at
/// a goal). Returns the cells from `start` to the goal.
struct Router<'a> {
    height: &'a [f32],
    kind: &'a [u8],
    wander: &'a [f32],
    mw: usize,
    mh: usize,
    dist: Vec<f32>,
    stamp: Vec<i32>,
    previous: Vec<i32>,
    run: i32,
    /// TS shares one heap with the floods; every user clears it first, so a heap of its own is equal.
    heap: MinHeap,
}

impl<'a> Router<'a> {
    fn new(height: &'a [f32], kind: &'a [u8], wander: &'a [f32], mw: usize, mh: usize) -> Self {
        let total = mw * mh;
        Self { height, kind, wander, mw, mh, dist: vec![0.0; total], stamp: vec![0; total], previous: vec![0; total], run: 0, heap: MinHeap::new(total) }
    }

    fn route(&mut self, spec: &RouteSpec, occupant: &[i16]) -> Option<Routed> {
        let (mw, mh) = (self.mw, self.mh);
        let total = mw * mh;
        self.run = self.run.wrapping_add(1);
        let run = self.run;
        self.heap.clear();
        let (goal_x, goal_y) = spec.goal_cell.map_or((0, 0), |goal| xy(goal, mw));
        let heuristic = |cell: usize| -> f64 {
            if spec.goal_cell.is_none() {
                return 0.0;
            }
            let (x, y) = xy(cell, mw);
            let dx = (x - goal_x) as f64;
            let dy = (y - goal_y) as f64;
            (dx * dx + dy * dy).sqrt()
        };
        self.stamp[spec.start] = run;
        self.dist[spec.start] = 0.0;
        self.previous[spec.start] = -1;
        self.heap.push(heuristic(spec.start), spec.start as i32);
        let mut expanded = 0_usize;
        let limit = spec.limit.unwrap_or(total * 8);
        let (start_x, start_y) = xy(spec.start, mw);
        while !self.heap.is_empty() {
            let cell = self.heap.pop() as usize;
            let cost = f64::from(self.dist[cell]);
            if self.heap.pop_key > (cost + heuristic(cell)) * 1.0001 + 0.01 {
                continue;
            }
            let joined = match (spec.goal_cell, spec.goal_test) {
                (Some(goal), _) => (cell == goal).then_some(-1),
                (None, Some(test)) => test(cell),
                (None, None) => None,
            };
            if let Some(joined) = joined {
                let mut cells = Vec::new();
                let mut at = cell as i32;
                while at >= 0 {
                    cells.push(at);
                    at = self.previous[at as usize];
                }
                cells.reverse();
                return Some(Routed { cells, joined });
            }
            expanded += 1;
            if expanded > limit {
                return None;
            }
            let (x, y) = xy(cell, mw);
            for n in 0..8 {
                let Some(next) = neighbour(x, y, n, mw, mh) else { continue };
                if !is_land_cell(self.kind, next) {
                    continue;
                }
                if occupant[next] != 0 {
                    continue;
                }
                let (nx, ny) = xy(next, mw);
                // Diagonal steps may not squeeze between two blocked cells.
                if n % 2 == 1 {
                    let a = y as usize * mw + nx as usize;
                    let b = ny as usize * mw + x as usize;
                    if !is_land_cell(self.kind, a) && !is_land_cell(self.kind, b) {
                        continue;
                    }
                }
                let length = NEIGHBOUR_LENGTH[n];
                let rise = f64::from(self.height[next]) - f64::from(self.height[cell]);
                let mut step = length
                    * (1.0
                        + 4.0 * (if rise > 0.0 { rise } else { 0.0 })
                        + 0.01 * (f64::from(self.height[next]) - LAND_FLOOR)
                        + 4.0 * f64::from(self.wander[next]));
                // Keep clear of other rivers' channels so the pixel paths, which bend a little, can stay apart.
                let crowded = (0..8).any(|m| neighbour(nx, ny, m, mw, mh).is_some_and(|around| occupant[around] != 0));
                if crowded {
                    let sx = nx - start_x;
                    let sy = ny - start_y;
                    let near_start = sx * sx + sy * sy <= 6;
                    if !near_start && spec.goal_test.is_none_or(|test| test(next).is_none()) {
                        continue;
                    }
                }
                if let Some(bias) = spec.bias {
                    let along = (f64::from(NEIGHBOUR_DX[n]) * bias.dx + f64::from(NEIGHBOUR_DY[n]) * bias.dy) / length;
                    if along < 0.0 {
                        step += bias.weight * -along * length;
                    }
                }
                let candidate = (cost + step) as f32;
                if self.stamp[next] == run && self.dist[next] <= candidate {
                    continue;
                }
                self.stamp[next] = run;
                self.dist[next] = candidate;
                self.previous[next] = cell as i32;
                self.heap.push(f64::from((f64::from(candidate) + heuristic(next)) as f32), next as i32);
            }
        }
        None
    }
}

fn nearest_land_cell(kind: &[u8], mw: usize, mh: usize, x: f64, y: f64, radius: i64) -> i32 {
    let cx = clamp(x.floor(), 0.0, mw as f64 - 1.0) as i64;
    let cy = clamp(y.floor(), 0.0, mh as f64 - 1.0) as i64;
    let centre = cy * mw as i64 + cx;
    if centre >= 0 && is_land_cell(kind, centre as usize) {
        return centre as i32;
    }
    let mut best = -1;
    let mut best_distance = i64::MAX;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let nx = cx + dx;
            let ny = cy + dy;
            if nx < 0 || ny < 0 || nx >= mw as i64 || ny >= mh as i64 {
                continue;
            }
            let cell = (ny * mw as i64 + nx) as usize;
            if !is_land_cell(kind, cell) {
                continue;
            }
            let d = dx * dx + dy * dy;
            if d < best_distance {
                best_distance = d;
                best = cell as i32;
            }
        }
    }
    best
}

/// Whether a neighbour of `cell` has kind `wanted`; -1 asks for the map edge.
fn touches_water(kind: &[u8], mw: usize, mh: usize, cell: usize, wanted: i32) -> bool {
    let (x, y) = xy(cell, mw);
    for n in 0..8 {
        match neighbour(x, y, n, mw, mh) {
            None => {
                if wanted == -1 {
                    return true;
                }
            }
            Some(next) => {
                if i32::from(kind[next]) == wanted {
                    return true;
                }
            }
        }
    }
    false
}

/// `NamedRoute`.
#[derive(Debug, Clone)]
struct NamedRoute<'g> {
    river: &'g ResolvedRiver,
    cells: Vec<i32>,
    parent_id: Option<String>,
    join_cell: i32,
    ends_in: RiverMouthKind,
    climb: f64,
}

/// The highest a route rises above the lowest point it has already passed: how far it runs uphill.
fn climb_of(height: &[f32], cells: &[i32]) -> f64 {
    climb_divide(height, cells).0
}

/// The cell where a route rises most above its lowest earlier point: the divide it must cross.
fn climb_divide(height: &[f32], cells: &[i32]) -> (f64, i32) {
    let mut lowest = f64::INFINITY;
    let mut climb = 0.0;
    let mut divide = cells.first().copied().unwrap_or(0);
    for &cell in cells {
        let value = f64::from(height[cell as usize]);
        if value < lowest {
            lowest = value;
        } else if value - lowest > climb {
            climb = value - lowest;
            divide = cell;
        }
    }
    (climb, divide)
}

/// A model range running close to a point, in map-width units, or `None` when none does.
fn nearest_range(geography: &ResolvedGeography, x: f64, y: f64, aspect: f64) -> Option<(&str, f64)> {
    let mut best: Option<(&str, f64)> = None;
    for range in &geography.ranges {
        let xs = &range.path.xs;
        let ys = &range.path.ys;
        for index in 0..xs.len() {
            let next = if index + 1 < xs.len() { index + 1 } else { index };
            let ax = xs[index];
            let ay = ys[index] * aspect;
            let bx = xs[next];
            let by = ys[next] * aspect;
            let px = x - ax;
            let py = y * aspect - ay;
            let dx = bx - ax;
            let dy = by - ay;
            let length = dx * dx + dy * dy;
            let t = if length == 0.0 { 0.0 } else { js_max(0.0, js_min(1.0, (px * dx + py * dy) / length)) };
            let distance = (px - t * dx).hypot(py - t * dy);
            let better = match best {
                None => true,
                Some((id, at)) => distance < at || (distance == at && js_less(&range.id, id)),
            };
            if better {
                best = Some((range.id.as_str(), distance));
            }
        }
    }
    best
}

/// The volcano nearest a point, and whether the point lies on its cone (within 1.3 radii).
fn nearest_volcano(geography: &ResolvedGeography, x: f64, y: f64, aspect: f64) -> Option<(&str, f64, bool)> {
    let mut best: Option<(&str, f64, bool)> = None;
    for volcano in &geography.volcanoes {
        let distance = (x - volcano.at.x).hypot((y - volcano.at.y) * aspect);
        if best.is_none_or(|(_, at, _)| distance < at) {
            best = Some((volcano.id.as_str(), distance, distance <= volcano.radius * 1.3));
        }
    }
    best
}

fn river_source_lake(river: &ResolvedRiver) -> Option<&str> {
    match &river.source {
        ResolvedRiverEnd::Lake { id, .. } => Some(id),
        _ => None,
    }
}

fn on_edge(mw: usize, mh: usize, cell: usize) -> bool {
    let x = cell % mw;
    let y = cell / mw;
    x == 0 || y == 0 || x == mw - 1 || y == mh - 1
}

/// A named river that could not reach its mouth, with the divide that stopped it when it has one
/// (`RiverFailure`): the id for the summary message and every field of the details object.
struct RiverFailure {
    river_id: String,
    fields: Map<String, Value>,
}

/// `NamedContext`; the TS `signal` is dropped (the engine has its own cancellation).
struct NamedContext<'c, 'a> {
    geography: &'a ResolvedGeography,
    macro_relief: &'a MacroRelief,
    router: &'c mut Router<'a>,
    occupant: &'c mut [i16],
    lake_of: &'a [i16],
    flood: &'a Flood,
    conditioned: &'a [f32],
    notes: &'c mut Vec<HydrologyNote>,
    seed: f64,
    collect_unreachable: bool,
}

/// The macro cell holding a frame point, moved to the nearest land cell within `radius`.
fn land_cell_at(macro_relief: &MacroRelief, x: f64, y: f64, radius: i64) -> i32 {
    nearest_land_cell(&macro_relief.kind, macro_relief.width, macro_relief.height, x * macro_relief.width as f64, y * macro_relief.height as f64, radius)
}

// ---------------------------------------------------------------------------------------------
// Meanders

struct MeanderContext<'c> {
    occupant: &'c mut [i16],
    kind: &'c [u8],
    height: &'c [f32],
    mw: usize,
    mh: usize,
    seed: f64,
    /// Cells reserved by rivers not yet built: a displaced route may not run over them.
    reserved: Option<&'c [u8]>,
}

fn foreign_cell(occupant: &[i16], mw: usize, mh: usize, cell: usize, own: i32) -> bool {
    let (x, y) = xy(cell, mw);
    for n in 0..8 {
        let Some(next) = neighbour(x, y, n, mw, mh) else { continue };
        let owner = i32::from(occupant[next]);
        if owner != 0 && owner != own {
            return true;
        }
    }
    let owner = i32::from(occupant[cell]);
    owner != 0 && owner != own
}

/// The meander trace's `visit`: extend the chain by `cell` unless it leaves land, touches another
/// river or runs over a reserved cell.
fn meander_visit(context: &MeanderContext, chain: &mut Vec<i32>, cell: usize, own: i32) -> bool {
    if chain.last() == Some(&(cell as i32)) {
        return true;
    }
    if context.kind[cell] != LAND || foreign_cell(context.occupant, context.mw, context.mh, cell, own) {
        return false;
    }
    if context.reserved.is_some_and(|reserved| reserved[cell] == 1) && i32::from(context.occupant[cell]) != own {
        return false;
    }
    chain.push(cell as i32);
    true
}

/// The meander trace's `lineTo`: a rounded straight line from the last cell to `(tx, ty)`.
fn meander_line_to(context: &MeanderContext, chain: &mut Vec<i32>, previous: &mut i32, target: (f64, f64), own: i32) -> bool {
    let (tx, ty) = target;
    let mw = context.mw;
    let fx = f64::from(*previous % mw as i32);
    let fy = (f64::from(*previous) / mw as f64).floor();
    let steps = js_max((tx - fx).abs(), (ty - fy).abs());
    let mut step = 1.0;
    while step <= steps {
        let x = js_round(fx + ((tx - fx) * step) / steps);
        let y = js_round(fy + ((ty - fy) * step) / steps);
        if x < 0.0 || y < 0.0 || x >= mw as f64 || y >= context.mh as f64 {
            return false;
        }
        if !meander_visit(context, chain, y as usize * mw + x as usize, own) {
            return false;
        }
        step += 1.0;
    }
    if let Some(&last) = chain.last() {
        *previous = last;
    }
    true
}

/// Give a least-cost route natural bends: its smoothed line is displaced sideways by a smooth noise
/// that dies away at both ends, and the result is traced back to 8-connected cells. A displaced route
/// that leaves land, touches another river or climbs noticeably is retried with half the amplitude,
/// and finally dropped. The flag is true when a new route replaced `cells` (TS returns a new array).
fn meander_route(cells: Vec<i32>, own: i32, context: &mut MeanderContext, name: &str) -> (Vec<i32>, bool) {
    let n = cells.len();
    if n < 30 {
        return (cells, false);
    }
    let mw = context.mw;
    let mut sx = vec![0.0_f64; n];
    let mut sy = vec![0.0_f64; n];
    for i in 0..n {
        let lo = i.saturating_sub(4);
        let hi = (n - 1).min(i + 4);
        let mut x = 0.0;
        let mut y = 0.0;
        for &cell in &cells[lo..=hi] {
            x += (cell as usize % mw) as f64 + 0.5;
            y += (cell as usize / mw) as f64 + 0.5;
        }
        sx[i] = x / (hi - lo + 1) as f64;
        sy[i] = y / (hi - lo + 1) as f64;
    }
    let mut arc = vec![0.0_f64; n];
    for i in 1..n {
        let ex = sx[i] - sx[i - 1];
        let ey = sy[i] - sy[i - 1];
        arc[i] = arc[i - 1] + (ex * ex + ey * ey).sqrt();
    }
    let original_climb = climb_of(context.height, &cells);
    let seed = seed_from_string(context.seed, &format!("meander:{name}"));
    let keep = 4;
    for attempt in 0..3 {
        let amplitude = clamp(0.09 * n as f64, 2.0, 13.0) / f64::from(1_u32 << attempt);
        let mut points: Vec<(f64, f64)> = Vec::new();
        for i in keep..n - keep {
            let a = i.saturating_sub(2);
            let b = (n - 1).min(i + 2);
            let mut tx = sx[b] - sx[a];
            let mut ty = sy[b] - sy[a];
            let length = (tx * tx + ty * ty).sqrt();
            if length == 0.0 {
                continue;
            }
            tx /= length;
            ty /= length;
            let taper = smoothstep(i.min(n - 1 - i) as f64 / 10.0);
            let offset = clamp((noise2(seed, arc[i] / 26.0, 0.37) * 2.0 - 1.0) * 1.7, -1.0, 1.0) * amplitude * taper;
            points.push((sx[i] - ty * offset, sy[i] + tx * offset));
        }
        let mut chain: Vec<i32> = cells[..keep].to_vec();
        let mut previous = cells[keep - 1];
        let mut valid = points.iter().all(|&(px, py)| meander_line_to(context, &mut chain, &mut previous, (px.floor(), py.floor()), own));
        if valid {
            valid = cells[n - keep..].iter().all(|&cell| {
                let cell = cell as usize;
                meander_line_to(context, &mut chain, &mut previous, ((cell % mw) as f64, (cell / mw) as f64), own)
            });
        }
        if !valid {
            continue;
        }
        // Drop loops: a cell visited twice cuts the chain back to its first visit.
        let mut seen: HashMap<i32, usize> = HashMap::new();
        let mut result: Vec<i32> = Vec::new();
        for &cell in &chain {
            if let Some(&at) = seen.get(&cell) {
                while result.len() > at + 1 {
                    if let Some(popped) = result.pop() {
                        seen.remove(&popped);
                    }
                }
                continue;
            }
            seen.insert(cell, result.len());
            result.push(cell);
        }
        if climb_of(context.height, &result) > original_climb + 8.0 {
            continue;
        }
        for &cell in &cells {
            if i32::from(context.occupant[cell as usize]) == own {
                context.occupant[cell as usize] = 0;
            }
        }
        for &cell in &result {
            context.occupant[cell as usize] = own as i16;
        }
        return (result, true);
    }
    (cells, false)
}

/// `unreachable(reason, details)`: the error of a river that cannot reach its mouth.
fn unreachable_mouth(river: &ResolvedRiver, reason: &str, details: Map<String, Value>) -> MapError {
    let mut fields = Map::new();
    fields.insert("riverId".into(), Value::from(river.id.clone()));
    fields.extend(details);
    MapError::new(UNREACHABLE_MOUTH, format!("River {} cannot reach its mouth: {reason}", river.id), Value::Object(fields))
}

/// `append(leg)`: push the cells of `leg` after its first onto the course, occupy them and return
/// the new current cell.
fn append_leg(cells: &mut Vec<i32>, occupant: &mut [i16], own_id: i32, leg: &[i32]) -> usize {
    for &cell in leg.iter().skip(1) {
        cells.push(cell);
        occupant[cell as usize] = own_id as i16;
    }
    cells.last().map_or(0, |&cell| cell as usize)
}

/// The cell a lake-sourced river starts from: the free shore cell nearest its first via point, or
/// the lowest one when it has none.
fn lake_outlet(context: &NamedContext, river: &ResolvedRiver, lake_id: &str, index: Option<i32>) -> Result<usize, MapError> {
    let macro_relief = context.macro_relief;
    let (mw, mh) = (macro_relief.width, macro_relief.height);
    let kind: &[u8] = &macro_relief.kind;
    // The first via point or the mouth point steers the choice of a lake's outlet.
    let first_via = river.via.first();
    let Some(lake) = context.geography.get_lake(lake_id) else {
        // TS dereferences the missing lake and throws a TypeError; resolution never lets it happen.
        return Err(MapError::new(
            "MAP_INTERNAL_ERROR",
            format!("River {} starts at lake {lake_id}, which the model does not hold", river.id),
            json!({ "riverId": river.id }),
        ));
    };
    let bounds = &lake.area.bounds;
    let x0 = js_max(0.0, (bounds.x0 * mw as f64).floor() - 2.0);
    let x1 = js_min(mw as f64 - 1.0, (bounds.x1 * mw as f64).ceil() + 2.0);
    let y0 = js_max(0.0, (bounds.y0 * mh as f64).floor() - 2.0);
    let y1 = js_min(mh as f64 - 1.0, (bounds.y1 * mh as f64).ceil() + 2.0);
    let mut best = -1_i64;
    let mut best_score = f64::INFINITY;
    let mut y = y0;
    while y <= y1 {
        let mut x = x0;
        while x <= x1 {
            let cell = y as usize * mw + x as usize;
            x += 1.0;
            if !is_land_cell(kind, cell) || context.occupant[cell] != 0 {
                continue;
            }
            let (cx, cy) = xy(cell, mw);
            let rim = (0..8).any(|n| neighbour(cx, cy, n, mw, mh).is_some_and(|next| Some(i32::from(context.lake_of[next])) == index));
            if !rim {
                continue;
            }
            let (fx, fy) = (cx as f64, cy as f64);
            let score = match first_via {
                None => f64::from(context.conditioned[cell]),
                Some(via) => (fx + 0.5 - via.x * mw as f64) * (fx + 0.5 - via.x * mw as f64) + (fy + 0.5 - via.y * mh as f64) * (fy + 0.5 - via.y * mh as f64),
            };
            if score < best_score {
                best_score = score;
                best = cell as i64;
            }
        }
        y += 1.0;
    }
    if best < 0 {
        return Err(unreachable_mouth(river, &format!("its source lake {lake_id} has no free shore"), Map::new()));
    }
    Ok(best as usize)
}

/// The cell a point-sourced river starts from: its land cell, or the first free land cell within
/// three rings when another river holds it.
fn point_source(context: &NamedContext, river: &ResolvedRiver, x: f64, y: f64) -> Result<usize, MapError> {
    let macro_relief = context.macro_relief;
    let (mw, mh) = (macro_relief.width, macro_relief.height);
    let start = land_cell_at(macro_relief, x, y, 8);
    if start < 0 {
        return Err(MapError::new(
            "MAP_RIVER_SOURCE_NOT_LAND",
            format!("The source of river {} has no land within reach", river.id),
            json!({ "riverId": river.id }),
        ));
    }
    let start = start as usize;
    if context.occupant[start] == 0 {
        return Ok(start);
    }
    let (sx, sy) = xy(start, mw);
    for r in 1..=3_i64 {
        for dy in -r..=r {
            for dx in -r..=r {
                let x = sx + dx;
                let y = sy + dy;
                if x < 0 || y < 0 || x >= mw as i64 || y >= mh as i64 {
                    continue;
                }
                let cell = y as usize * mw + x as usize;
                if is_land_cell(&macro_relief.kind, cell) && context.occupant[cell] == 0 {
                    return Ok(cell);
                }
            }
        }
    }
    Err(unreachable_mouth(river, "its source is already taken by another river", Map::new()))
}

/// Route one named river: the body of the TS `try` in `routeNamedRivers`.
fn route_named_river<'a>(
    context: &mut NamedContext<'_, 'a>,
    river: &'a ResolvedRiver,
    own_id: i32,
    routed: &[NamedRoute<'a>],
    lake_index: &HashMap<&str, i32>,
) -> Result<NamedRoute<'a>, MapError> {
    let macro_relief = context.macro_relief;
    let geography = context.geography;
    let (mw, mh) = (macro_relief.width, macro_relief.height);
    let kind: &[u8] = &macro_relief.kind;
    let lake_of = context.lake_of;
    let conditioned = context.conditioned;
    let start = match &river.source {
        ResolvedRiverEnd::Lake { id, .. } => lake_outlet(context, river, id, lake_index.get(id.as_str()).copied())?,
        ResolvedRiverEnd::Point { x, y } => point_source(context, river, *x, *y)?,
        _ => {
            return Err(MapError::new(
                "MAP_RIVER_SOURCE_NOT_LAND",
                format!("River {} must start at a point or a lake", river.id),
                json!({ "riverId": river.id }),
            ));
        }
    };
    let mut cells: Vec<i32> = vec![start as i32];
    context.occupant[start] = own_id as i16;
    let mut current = start;
    for via in &river.via {
        let target = land_cell_at(macro_relief, via.x, via.y, 6);
        if target < 0 || target as usize == current || context.occupant[target as usize] != 0 {
            continue;
        }
        let Some(leg) = context.router.route(&RouteSpec::goal(current, target as usize), context.occupant) else {
            let mut details = Map::new();
            details.insert("via".into(), json!({ "x": via.x, "y": via.y }));
            return Err(unreachable_mouth(river, "a via point cannot be reached over land", details));
        };
        current = append_leg(&mut cells, context.occupant, own_id, &leg.cells);
    }
    let mut join_cell = -1;
    let mut parent_id: Option<String> = None;
    let mut ends_in = RiverMouthKind::Sea;
    let mouth = &river.mouth;
    // A river that has run a while keeps its general direction toward an open "sea" mouth.
    let mut bias: Option<Bias> = None;
    if cells.len() >= 12 {
        let (cx, cy) = xy(current, mw);
        let (sx, sy) = xy(start, mw);
        let dx = (cx - sx) as f64;
        let dy = (cy - sy) as f64;
        let length = (dx * dx + dy * dy).sqrt();
        if length >= 8.0 {
            bias = Some(Bias { dx: dx / length, dy: dy / length, weight: 1.5 });
        }
    }
    let final_leg = match mouth {
        ResolvedRiverEnd::Sea { id } => {
            let test = |cell: usize| (touches_water(kind, mw, mh, cell, i32::from(SEA)) || on_edge(mw, mh, cell)).then_some(-1);
            let spec = RouteSpec { start: current, goal_cell: None, goal_test: Some(&test), bias, limit: None };
            let Some(found) = context.router.route(&spec, context.occupant) else {
                return Err(unreachable_mouth(river, &format!("no coast of {id} lies on its land"), Map::new()));
            };
            found
        }
        ResolvedRiverEnd::Lake { id, .. } => {
            let index = lake_index.get(id.as_str()).copied();
            let test = |cell: usize| {
                let (x, y) = xy(cell, mw);
                (0..8).any(|n| neighbour(x, y, n, mw, mh).is_some_and(|next| Some(i32::from(lake_of[next])) == index)).then_some(-1)
            };
            let spec = RouteSpec { start: current, goal_cell: None, goal_test: Some(&test), bias: None, limit: None };
            let Some(found) = context.router.route(&spec, context.occupant) else {
                return Err(unreachable_mouth(river, &format!("lake {id} is not reachable over land"), Map::new()));
            };
            ends_in = RiverMouthKind::Lake;
            found
        }
        ResolvedRiverEnd::River { id } => {
            let parent_owner = routed.iter().position(|route| route.river.id == *id).map_or(-1, |index| index as i32) + 1;
            let occupant: &[i16] = context.occupant;
            let test = |cell: usize| {
                let (x, y) = xy(cell, mw);
                (0..8).find_map(|n| neighbour(x, y, n, mw, mh).filter(|&next| i32::from(occupant[next]) == parent_owner)).map(|next| next as i32)
            };
            let spec = RouteSpec { start: current, goal_cell: None, goal_test: Some(&test), bias: None, limit: None };
            let Some(found) = context.router.route(&spec, occupant) else {
                return Err(unreachable_mouth(river, &format!("river {id} is not reachable over land"), Map::new()));
            };
            parent_id = Some(id.clone());
            join_cell = found.joined;
            ends_in = RiverMouthKind::River;
            found
        }
        ResolvedRiverEnd::Point { x, y } => {
            let target = land_cell_at(macro_relief, *x, *y, 8);
            if target < 0 {
                return Err(unreachable_mouth(river, "its mouth lies far from any land", Map::new()));
            }
            let target = target as usize;
            if target != current && i32::from(context.occupant[target]) == own_id {
                // The course already runs through the mouth's cell, which happens when the last via
                // point lies within a cell of the mouth: the river ends there instead of looking for
                // a way back into its own bed, which the router never enters.
                let cut = cells.iter().rposition(|&cell| cell as usize == target).map_or(0, |at| at + 1);
                for cell in cells.split_off(cut) {
                    context.occupant[cell as usize] = 0;
                }
                current = target;
            }
            if target == current {
                Routed { cells: vec![current as i32], joined: -1 }
            } else {
                let Some(found) = context.router.route(&RouteSpec::goal(current, target), context.occupant) else {
                    return Err(unreachable_mouth(river, "its mouth cannot be reached over land", Map::new()));
                };
                found
            }
        }
    };
    current = append_leg(&mut cells, context.occupant, own_id, &final_leg.cells);
    match mouth {
        ResolvedRiverEnd::Point { .. } => {
            // Past a mouth drawn on land, the river follows the conditioned flow to the water.
            let mut guard = 4096;
            loop {
                let proceed = guard > 0;
                guard -= 1;
                if !proceed
                    || touches_water(kind, mw, mh, current, i32::from(SEA))
                    || touches_water(kind, mw, mh, current, i32::from(LAKE))
                    || on_edge(mw, mh, current)
                {
                    break;
                }
                let next = context.flood.receiver[current];
                if next < 0 || context.occupant[next as usize] != 0 {
                    break;
                }
                cells.push(next);
                context.occupant[next as usize] = own_id as i16;
                current = next as usize;
            }
            ends_in = if touches_water(kind, mw, mh, current, i32::from(LAKE)) {
                RiverMouthKind::Lake
            } else if touches_water(kind, mw, mh, current, i32::from(SEA)) {
                RiverMouthKind::Sea
            } else {
                RiverMouthKind::Edge
            };
        }
        ResolvedRiverEnd::Sea { .. } => {
            ends_in = if touches_water(kind, mw, mh, current, i32::from(SEA)) { RiverMouthKind::Sea } else { RiverMouthKind::Edge };
        }
        _ => {}
    }
    let mut meander = MeanderContext { occupant: &mut *context.occupant, kind, height: conditioned, mw, mh, seed: context.seed, reserved: None };
    let (cells, _) = meander_route(cells, own_id, &mut meander, &river.id);
    let climb = climb_of(conditioned, &cells);
    // A drawn river is authoritative over the relief: where its course rises over a divide, the
    // bed is burned to a monotone descent below, which cuts a gorge through the cone, foothill
    // or range slope (ADR 0071). Each such crossing is reported with its location.
    if climb > MAXIMUM_RIVER_CLIMB {
        context.notes.push(carved_crossing(geography, conditioned, river, &cells, climb, mw, mh));
    }
    Ok(NamedRoute { river, cells, parent_id, join_cell, ends_in, climb })
}

/// The `MAP_RIVER_CARVED_CROSSING` note of a course that climbs over a divide.
fn carved_crossing(
    geography: &ResolvedGeography,
    conditioned: &[f32],
    river: &ResolvedRiver,
    cells: &[i32],
    climb: f64,
    mw: usize,
    mh: usize,
) -> HydrologyNote {
    let divide = climb_divide(conditioned, cells).1 as usize;
    let cx = (divide % mw) as f64 + 0.5;
    let cy = (divide / mw) as f64 + 0.5;
    let aspect = mh as f64 / mw as f64;
    let range = nearest_range(geography, cx / mw as f64, cy / mh as f64, aspect);
    let volcano = nearest_volcano(geography, cx / mw as f64, cy / mh as f64, aspect);
    let volcano_inside = volcano.filter(|&(_, _, inside)| inside);
    let close_range = range.filter(|&(_, distance)| distance <= 0.06);
    let suffix = match (volcano_inside, close_range) {
        (Some((id, _, _)), _) => format!(" (the slope of volcano {id})"),
        (None, Some((id, _))) => format!(" (the range {id})"),
        (None, None) => String::new(),
    };
    let x = (cx * 2.0).floor();
    let y = (cy * 2.0).floor();
    let mut divide_details = Map::new();
    divide_details.insert("x".into(), json_number(x));
    divide_details.insert("y".into(), json_number(y));
    divide_details.insert("height".into(), json_number(js_round(f64::from(conditioned[divide]))));
    if let Some((id, _)) = range {
        divide_details.insert("nearestRange".into(), Value::from(id));
    }
    if let Some((id, distance)) = close_range {
        divide_details.insert("range".into(), Value::from(id));
        divide_details.insert("rangeDistance".into(), json_number(js_round(distance * 1000.0) / 1000.0));
    }
    if let Some((id, _, _)) = volcano_inside {
        divide_details.insert("volcano".into(), Value::from(id));
    }
    let mut details = Map::new();
    details.insert("riverId".into(), Value::from(river.id.clone()));
    details.insert("climb".into(), json_number(js_round(climb)));
    details.insert("limit".into(), json_number(MAXIMUM_RIVER_CLIMB));
    details.insert("divide".into(), Value::Object(divide_details));
    note(
        "MAP_RIVER_CARVED_CROSSING",
        HydrologySeverity::Warning,
        format!(
            "River {} crosses a divide {} height units above its bed near ({}, {}); its valley is carved through it{suffix}",
            river.id,
            js_number(js_round(climb)),
            js_number(x),
            js_number(y)
        ),
        Value::Object(details),
    )
}

fn route_named_rivers<'a>(context: &mut NamedContext<'_, 'a>) -> Result<Vec<NamedRoute<'a>>, MapError> {
    let geography = context.geography;
    let mut routed: Vec<NamedRoute<'a>> = Vec::new();
    let mut done: HashSet<&str> = HashSet::new();
    let mut pending: Vec<&'a ResolvedRiver> = geography.rivers.iter().collect();
    pending.sort_by(|a, b| numeric_or(b.size - a.size, || a.id.encode_utf16().cmp(b.id.encode_utf16())));
    let mut lake_index: HashMap<&str, i32> = HashMap::new();
    for (index, lake) in geography.lakes.iter().enumerate() {
        lake_index.insert(lake.id.as_str(), index as i32 + 1);
    }
    // Every river that cannot reach its mouth is collected, so one run shows all of them.
    let mut failures: Vec<RiverFailure> = Vec::new();
    let mut failed: HashSet<&str> = HashSet::new();
    while !pending.is_empty() {
        let ready: Vec<&'a ResolvedRiver> = pending
            .iter()
            .copied()
            .filter(|river| match &river.mouth {
                ResolvedRiverEnd::River { id } => done.contains(id.as_str()) || failed.contains(id.as_str()),
                _ => true,
            })
            .collect();
        if ready.is_empty() {
            let ids: Vec<&str> = pending.iter().take(20).map(|river| river.id.as_str()).collect();
            return Err(MapError::new("MAP_RIVER_CYCLE", "Rivers flow into each other in a cycle", json!({ "rivers": ids })));
        }
        for river in ready {
            if let Some(at) = pending.iter().position(|other| std::ptr::eq(*other, river)) {
                pending.remove(at);
            }
            let own_id = routed.len() as i32 + 1;
            if let ResolvedRiverEnd::River { id } = &river.mouth
                && failed.contains(id.as_str())
            {
                failed.insert(river.id.as_str());
                let mut fields = Map::new();
                fields.insert("riverId".into(), Value::from(river.id.clone()));
                fields.insert("reason".into(), Value::from(format!("its mouth river {id} cannot be routed")));
                fields.insert("blockedBy".into(), Value::from(id.clone()));
                failures.push(RiverFailure { river_id: river.id.clone(), fields });
                continue;
            }
            match route_named_river(context, river, own_id, &routed, &lake_index) {
                Ok(route) => {
                    routed.push(route);
                    done.insert(river.id.as_str());
                }
                Err(error) if error.code == UNREACHABLE_MOUTH => {
                    // Release what the failed route took so later rivers see the ground free.
                    for owner in context.occupant.iter_mut() {
                        if i32::from(*owner) == own_id {
                            *owner = 0;
                        }
                    }
                    failed.insert(river.id.as_str());
                    let prefix = format!("River {} cannot reach its mouth: ", river.id);
                    let mut fields = Map::new();
                    fields.insert("riverId".into(), Value::from(river.id.clone()));
                    fields.insert("reason".into(), Value::from(error.message.replacen(&prefix, "", 1)));
                    if let Value::Object(details) = error.details {
                        fields.extend(details);
                    }
                    failures.push(RiverFailure { river_id: river.id.clone(), fields });
                }
                Err(error) => return Err(error),
            }
        }
    }
    if let Some(first) = failures.first() {
        let message = if failures.len() == 1 {
            let reason = first.fields.get("reason").and_then(Value::as_str).unwrap_or_default();
            format!("River {} cannot reach its mouth: {reason}", first.river_id)
        } else {
            let ids: Vec<&str> = failures.iter().take(12).map(|failure| failure.river_id.as_str()).collect();
            format!(
                "{} rivers cannot reach their mouths: {}{}; the details list each reason and divide",
                failures.len(),
                ids.join(", "),
                if failures.len() > 12 { ", ..." } else { "" }
            )
        };
        // The first failure keeps the fields earlier releases returned for a single river.
        let mut details = first.fields.clone();
        details.insert("rivers".into(), Value::Array(failures.iter().map(|failure| Value::Object(failure.fields.clone())).collect()));
        if !context.collect_unreachable {
            return Err(MapError::new(UNREACHABLE_MOUTH, message, Value::Object(details)));
        }
        context.notes.push(note(UNREACHABLE_MOUTH, HydrologySeverity::Error, message, Value::Object(details)));
    }
    Ok(routed)
}

// ---------------------------------------------------------------------------------------------
// Deltas

const DELTA_COS: f64 = 0.766_044_4;
const DELTA_SIN: f64 = 0.642_787_6;

/// The state `addDeltas` reads and writes besides the river list (its unused `geography` dropped).
struct DeltaContext<'c, 'a> {
    router: &'c mut Router<'a>,
    occupant: &'c mut [i16],
    kind: &'a [u8],
    mw: usize,
    mh: usize,
    notes: &'c mut Vec<HydrologyNote>,
}

fn add_deltas(rivers: &mut Vec<MacroRiver>, named: &[NamedRoute], context: &mut DeltaContext) {
    let (mw, mh, kind) = (context.mw, context.mh, context.kind);
    for route in named {
        if !route.river.delta || (route.ends_in != RiverMouthKind::Sea && route.ends_in != RiverMouthKind::Lake) {
            continue;
        }
        let n = route.cells.len();
        if n < 14 {
            context.notes.push(note(
                "MAP_RIVER_DELTA_SKIPPED",
                HydrologySeverity::Info,
                format!("River {} is too short for a delta", route.river.id),
                json!({ "riverId": route.river.id }),
            ));
            continue;
        }
        let b = n - 1 - clamp(js_round(0.14 * n as f64), 6.0, 28.0) as usize;
        let branch = route.cells[b] as usize;
        let last = route.cells[n - 1] as usize;
        let (bx, by) = xy(branch, mw);
        let (lx, ly) = xy(last, mw);
        let mut dx = (lx - bx) as f64;
        let mut dy = (ly - by) as f64;
        let length = (dx * dx + dy * dy).sqrt();
        if length == 0.0 {
            continue;
        }
        dx /= length;
        dy /= length;
        let mut made = 0;
        for sign in [1.0, -1.0] {
            let rx = dx * DELTA_COS - dy * DELTA_SIN * sign;
            let ry = dx * DELTA_SIN * sign + dy * DELTA_COS;
            // The first cell is a free neighbour of the branch cell on this side of the main channel.
            let mut start = -1_i64;
            let mut best = f64::NEG_INFINITY;
            for k in 0..8 {
                let Some(cell) = neighbour(bx, by, k, mw, mh) else { continue };
                if !is_land_cell(kind, cell) || context.occupant[cell] != 0 {
                    continue;
                }
                let score = f64::from(NEIGHBOUR_DX[k]) * rx + f64::from(NEIGHBOUR_DY[k]) * ry;
                if score > best {
                    best = score;
                    start = cell as i64;
                }
            }
            if start < 0 {
                continue;
            }
            let start = start as usize;
            let own_id = rivers.len() as i32 + 1;
            context.occupant[start] = own_id as i16;
            // The channel fans out at an angle and ends at the first coast it reaches.
            let water = i32::from(if route.ends_in == RiverMouthKind::Lake { LAKE } else { SEA });
            let test = |cell: usize| touches_water(kind, mw, mh, cell, water).then_some(-1);
            let spec = RouteSpec { start, goal_cell: None, goal_test: Some(&test), bias: Some(Bias { dx: rx, dy: ry, weight: 3.0 }), limit: Some(20_000) };
            let found = context.router.route(&spec, context.occupant);
            let Some(found) = found.filter(|found| found.cells.len() <= 4 * (n - 1 - b) + 16) else {
                context.occupant[start] = 0;
                continue;
            };
            let cells = found.cells;
            for &cell in &cells {
                context.occupant[cell as usize] = own_id as i16;
            }
            let Some(parent_index) = rivers.iter().position(|river| river.id == route.river.id) else { continue };
            let parent = &rivers[parent_index];
            let at = parent.cells.iter().position(|&cell| cell as usize == branch).unwrap_or(0);
            let share = 0.4 * f64::from(parent.catchment[at]);
            rivers.push(MacroRiver {
                id: format!("{}~delta{}", route.river.id, made + 1),
                name: route.river.name.clone(),
                named: true,
                parent: parent_index as i32,
                join_cell: branch as i32,
                junction: RiverJunctionKind::Distributary,
                size: js_max(1.0, route.river.size - 1.0),
                ends_in: route.ends_in,
                catchment: vec![share as f32; cells.len()],
                width: vec![0; cells.len()],
                order: 1,
                climb: 0.0,
                cells,
            });
            made += 1;
        }
        if made == 0 {
            context.notes.push(note(
                "MAP_RIVER_DELTA_SKIPPED",
                HydrologySeverity::Info,
                format!("River {} has no room for distributaries near its mouth", route.river.id),
                json!({ "riverId": route.river.id }),
            ));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The accumulation network

struct StreamSet {
    is_stream: Vec<u8>,
    threshold: f64,
}

struct StreamInput<'a> {
    flood: &'a Flood,
    acc: &'a [f32],
    kind: &'a [u8],
    channel: &'a [u8],
    budget_cells: f64,
    count: Option<f64>,
}

fn select_streams(input: &StreamInput) -> StreamSet {
    let (flood, acc, kind, channel) = (input.flood, input.acc, input.kind, input.channel);
    let total = acc.len();
    let mut is_stream = vec![0_u8; total];
    let minimum = 6.0;
    if input.budget_cells < 8.0 || input.count == Some(0.0) {
        return StreamSet { is_stream, threshold: f64::INFINITY };
    }
    let candidate = |cell: usize| is_land_cell(kind, cell) && channel[cell] == 0 && f64::from(acc[cell]) >= minimum;
    let mut values: Vec<f32> = (0..total).filter(|&cell| candidate(cell)).map(|cell| acc[cell]).collect();
    let candidates = values.len();
    if candidates == 0 {
        return StreamSet { is_stream, threshold: f64::INFINITY };
    }
    // `Float32Array.prototype.sort`: ascending, -0 before +0 (no NaN reaches it: every value is >= 6).
    values.sort_by(f32::total_cmp);
    let keep = js_min(candidates as f64, input.budget_cells.floor());
    if keep.is_nan() {
        // A NaN budget: TS reads `values[NaN]`, so the threshold is NaN and no cell is a stream.
        return StreamSet { is_stream, threshold: f64::NAN };
    }
    let threshold = js_max(minimum, f64::from(values[candidates - keep as usize]));
    for (cell, stream) in is_stream.iter_mut().enumerate() {
        if is_land_cell(kind, cell) && channel[cell] == 0 && f64::from(acc[cell]) >= threshold {
            *stream = 1;
        }
    }
    // Systems: the trees that drain to one outlet. Keep the largest when a count is given and drop dust.
    let mut root = vec![-1_i32; total];
    let mut size = vec![0_i32; total];
    for &cell in &flood.order[..flood.count] {
        let cell = cell as usize;
        if is_stream[cell] == 0 {
            continue;
        }
        let receiver = flood.receiver[cell];
        let root_cell = if receiver >= 0 && is_stream[receiver as usize] == 1 { root[receiver as usize] } else { cell as i32 };
        root[cell] = root_cell;
        if root_cell >= 0 {
            size[root_cell as usize] = size[root_cell as usize].wrapping_add(1);
        }
    }
    let mut roots: Vec<usize> = (0..total).filter(|&cell| is_stream[cell] == 1 && root[cell] == cell as i32).collect();
    roots.sort_by(|&a, &b| numeric_or(f64::from(acc[b]) - f64::from(acc[a]), || a.cmp(&b)));
    let mut keep_root = vec![false; total];
    let mut kept = 0_usize;
    for &cell in &roots {
        if size[cell] < 8 {
            continue;
        }
        if input.count.is_some_and(|count| kept as f64 >= count) {
            break;
        }
        keep_root[cell] = true;
        kept += 1;
    }
    for (cell, stream) in is_stream.iter_mut().enumerate() {
        if *stream == 1 && !(root[cell] >= 0 && keep_root[root[cell] as usize]) {
            *stream = 0;
        }
    }
    prune_stubs(&mut is_stream, flood);
    StreamSet { is_stream, threshold }
}

/// Remove short headwater stubs (fewer than 5 cells between a source and the next confluence).
/// (The TS `mw` and `mh` parameters are unused and dropped.)
fn prune_stubs(is_stream: &mut [u8], flood: &Flood) {
    let total = is_stream.len();
    let mut children = vec![0_u8; total];
    let receiver_of = |cell: usize| flood.receiver.get(cell).copied().unwrap_or(-1);
    for _round in 0..3 {
        children.fill(0);
        for cell in 0..total {
            if is_stream[cell] == 0 {
                continue;
            }
            let receiver = receiver_of(cell);
            if receiver >= 0 && is_stream[receiver as usize] == 1 {
                children[receiver as usize] = children[receiver as usize].wrapping_add(1);
            }
        }
        let mut removed = 0;
        for cell in 0..total {
            if is_stream[cell] == 0 || children[cell] != 0 {
                continue;
            }
            let mut path: Vec<usize> = Vec::new();
            let mut at = cell;
            while is_stream[at] == 1 && children[at] <= 1 {
                path.push(at);
                let receiver = receiver_of(at);
                if receiver < 0 || is_stream[receiver as usize] == 0 {
                    break;
                }
                if children[receiver as usize] >= 2 {
                    break;
                }
                at = receiver as usize;
            }
            // A stub that ends at a confluence (or an outlet with a sibling) is short.
            let Some(&last) = path.last() else { continue };
            let receiver = receiver_of(last);
            let joins = receiver >= 0 && is_stream[receiver as usize] == 1 && children[receiver as usize] >= 2;
            if joins && path.len() < 5 {
                for &stub in &path {
                    is_stream[stub] = 0;
                }
                removed += 1;
            }
        }
        if removed == 0 {
            break;
        }
    }
}

/// The inputs of `decomposeStreams` (its unused `channel` dropped).
struct DecomposeInput<'c, 'a> {
    stream: &'c StreamSet,
    flood: &'c Flood,
    acc: &'c [f32],
    named: &'c [NamedRoute<'a>],
    river_index: &'c HashMap<String, usize>,
    occupant: &'c mut [i16],
    kind: &'c [u8],
    height: &'c [f32],
    seed: f64,
    mw: usize,
    mh: usize,
}

struct StackItem {
    cell: usize,
    parent: i32,
    join: i32,
    ends: RiverMouthKind,
}

fn decompose_streams(input: &mut DecomposeInput, rivers: &mut Vec<MacroRiver>) {
    let (flood, acc, mw, mh) = (input.flood, input.acc, input.mw, input.mh);
    let stream: &StreamSet = input.stream;
    let is_stream: &[u8] = &stream.is_stream;
    let total = is_stream.len();
    // Which named river owns each channel cell (a later route overwrites, as `Map.set` does).
    let mut channel_owner: HashMap<usize, i32> = HashMap::new();
    for route in input.named {
        let index = input.river_index.get(&route.river.id).map_or(-1, |&index| index as i32);
        for &cell in &route.cells {
            channel_owner.insert(cell as usize, index);
        }
    }
    let receiver_of = |cell: usize| flood.receiver.get(cell).copied().unwrap_or(-1);
    let mut roots: Vec<usize> = Vec::new();
    for cell in 0..total {
        if is_stream[cell] == 0 {
            continue;
        }
        let receiver = receiver_of(cell);
        if receiver < 0 || is_stream[receiver as usize] == 0 {
            roots.push(cell);
        }
    }
    roots.sort_by(|&a, &b| numeric_or(f64::from(acc[b]) - f64::from(acc[a]), || a.cmp(&b)));
    let mut counter = 0;
    for &root_cell in &roots {
        let receiver = receiver_of(root_cell);
        let owner = if receiver >= 0 { channel_owner.get(&(receiver as usize)).copied() } else { None };
        let mut stack: Vec<StackItem> = vec![StackItem {
            cell: root_cell,
            parent: owner.unwrap_or(-1),
            join: if owner.is_none() { -1 } else { receiver },
            ends: if owner.is_none() { RiverMouthKind::Sea } else { RiverMouthKind::River },
        }];
        while let Some(item) = stack.pop() {
            // River ids are 16 bits wide; the network stops growing long before that matters.
            if rivers.len() >= 30_000 {
                return;
            }
            let mut chain: Vec<i32> = Vec::new();
            let mut cell = item.cell;
            let reserved = rivers.len() as i32;
            let spawned_from = stack.len();
            loop {
                chain.push(cell as i32);
                let (x, y) = xy(cell, mw);
                let mut best: Option<usize> = None;
                let mut others: Vec<usize> = Vec::new();
                for n in 0..8 {
                    let Some(next) = neighbour(x, y, n, mw, mh) else { continue };
                    if is_stream[next] == 0 || receiver_of(next) != cell as i32 {
                        continue;
                    }
                    match best {
                        Some(current) if !(acc[next] > acc[current] || (acc[next] == acc[current] && next < current)) => others.push(next),
                        _ => {
                            if let Some(current) = best {
                                others.push(current);
                            }
                            best = Some(next);
                        }
                    }
                }
                let Some(best) = best else { break };
                others.sort_by(|&a, &b| numeric_or(f64::from(acc[a]) - f64::from(acc[b]), || b.cmp(&a)));
                for &other in &others {
                    stack.push(StackItem { cell: other, parent: reserved, join: cell as i32, ends: RiverMouthKind::River });
                }
                cell = best;
            }
            chain.reverse();
            let original = chain.clone();
            let mut changed = false;
            counter += 1;
            let id = format!("stream:{counter}");
            if chain.len() >= 30 && rivers.len() < 30_000 {
                let own = rivers.len() as i32 + 1;
                for &c in &chain {
                    input.occupant[c as usize] = own as i16;
                }
                let mut meander = MeanderContext {
                    occupant: &mut *input.occupant,
                    kind: input.kind,
                    height: input.height,
                    mw,
                    mh,
                    seed: input.seed,
                    reserved: Some(is_stream),
                };
                (chain, changed) = meander_route(chain, own, &mut meander, &id);
                if changed {
                    // Tributaries that were to join a cell of the old route join the nearest cell of the new one.
                    for spawned in &mut stack[spawned_from..] {
                        let (jx, jy) = xy(spawned.join as usize, mw);
                        let mut nearest = spawned.join;
                        let mut best = i64::MAX;
                        for &c in &chain {
                            let (cx, cy) = xy(c as usize, mw);
                            let d = (cx - jx) * (cx - jx) + (cy - jy) * (cy - jy);
                            if d < best {
                                best = d;
                                nearest = c;
                            }
                        }
                        spawned.join = nearest;
                    }
                }
            }
            let catchment: Vec<f32> = (0..chain.len())
                .map(|index| {
                    if changed { acc[original[(original.len() - 1).min((index * original.len()) / chain.len())] as usize] } else { acc[chain[index] as usize] }
                })
                .collect();
            let length = chain.len();
            rivers.push(MacroRiver {
                id,
                name: None,
                named: false,
                cells: chain,
                parent: item.parent,
                join_cell: item.join,
                junction: if item.parent < 0 { RiverJunctionKind::None } else { RiverJunctionKind::Tributary },
                size: 0.0,
                ends_in: item.ends,
                catchment,
                width: vec![0; length],
                order: 1,
                climb: 0.0,
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Widths and orders

/// Widths of declared sizes 1 to 5 at the mouth.
const SIZE_WIDTH: [f64; 6] = [3.0, 3.0, 4.0, 6.0, 8.0, 10.0];

/// `SIZE_WIDTH[size] ?? 3`: only an integral size in range indexes the table.
fn size_width(size: f64) -> f64 {
    if size.fract() == 0.0 && (0.0..=5.0).contains(&size) { SIZE_WIDTH[size as usize] } else { 3.0 }
}

fn compute_widths(rivers: &mut [MacroRiver], threshold: f64) {
    let mut maximum = 1.0;
    for river in rivers.iter() {
        for &value in &river.catchment {
            if f64::from(value) > maximum {
                maximum = f64::from(value);
            }
        }
    }
    let minimum = if threshold.is_finite() { js_max(threshold, 4.0) } else { 8.0 };
    let span = log2_approx(maximum / minimum);
    for river in rivers.iter_mut() {
        let cells = river.cells.len();
        let mut running = 3.0;
        for index in 0..cells {
            let ratio = f64::from(river.catchment[index]) / minimum;
            let mut bin = if span > 0.001 { 3.0 + ((8.0 * log2_approx(ratio)) / span).floor() } else { 3.0 };
            if river.named && river.junction != RiverJunctionKind::Distributary {
                let ramp = 3.0 + js_round((size_width(river.size) - 3.0) * ((index + 1) as f64 / cells as f64));
                if ramp > bin {
                    bin = ramp;
                }
            }
            if bin > running {
                running = bin;
            }
            river.width[index] = to_uint8(clamp(running, 3.0, 11.0));
        }
    }
    // A river below a confluence is at least as wide as each river that joined it.
    for index in (0..rivers.len()).rev() {
        let child = &rivers[index];
        if child.parent < 0 || child.junction != RiverJunctionKind::Tributary {
            continue;
        }
        let parent_index = child.parent as usize;
        let join_cell = child.join_cell;
        // `child.width[length - 1]` is undefined for an empty river, and no width is below it.
        let Some(&floor) = child.width.get(child.cells.len().wrapping_sub(1)) else { continue };
        let parent = &mut rivers[parent_index];
        let Some(at) = parent.cells.iter().position(|&cell| cell == join_cell) else { continue };
        for width in &mut parent.width[at..] {
            if *width < floor {
                *width = floor;
            }
        }
    }
}

fn compute_orders(rivers: &mut [MacroRiver]) {
    for index in (0..rivers.len()).rev() {
        let (parent_index, order) = (rivers[index].parent, rivers[index].order);
        if parent_index < 0 {
            continue;
        }
        let parent = &mut rivers[parent_index as usize];
        if order + 1 > parent.order {
            parent.order = order + 1;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Carving

/// Stream-power constant: height lost per iteration is `K * sqrt(catchment) * slope`.
const STREAM_POWER: f64 = 0.06;
const CARVING_STEPS: usize = 8;

/// `radiusOf`: the floodplain radius of a river of this width index.
fn radius_of(width: u8) -> f64 {
    if width < 5 { 0.0 } else { 1.5 + f64::from(width - 5) }
}

/// The nearest-wide-river transform of `carveValleys`.
struct Floodplain {
    width_at: Vec<u8>,
    nearest: Vec<i32>,
    distance: Vec<f32>,
    mw: usize,
}

impl Floodplain {
    fn relax(&mut self, cell: usize, x: usize, y: usize, neighbour: usize) {
        let source = self.nearest[neighbour];
        if source < 0 {
            return;
        }
        let source = source as usize;
        let dx = x as f64 - (source % self.mw) as f64;
        let dy = y as f64 - (source / self.mw) as f64;
        let d = (dx * dx + dy * dy).sqrt();
        if d < f64::from(self.distance[cell]) && d <= radius_of(self.width_at[source]) {
            self.distance[cell] = d as f32;
            self.nearest[cell] = source as i32;
        }
    }
}

fn carve_valleys(macro_relief: &MacroRelief, rivers: &[MacroRiver]) -> (Vec<f32>, Vec<u8>) {
    let (mw, mh) = (macro_relief.width, macro_relief.height);
    let total = mw * mh;
    let mut heights = macro_relief.heights.clone();
    let before = macro_relief.heights.clone();
    for _step in 0..CARVING_STEPS {
        for river in rivers {
            let cells = &river.cells;
            for k in 0..cells.len() {
                let cell = cells[k] as usize;
                let receiver = if k + 1 < cells.len() { f64::from(heights[cells[k + 1] as usize]) } else { LAND_FLOOR };
                let drop = f64::from(heights[cell]) - receiver;
                if drop <= 0.0 {
                    continue;
                }
                let loss = js_min(STREAM_POWER * f64::from(river.catchment[k]).sqrt() * drop, 0.35 * drop);
                heights[cell] = js_max(LAND_FLOOR + 0.4, f64::from(heights[cell]) - loss) as f32;
            }
        }
    }
    // Beds never rise downstream.
    for river in rivers {
        let mut level = f64::INFINITY;
        for &cell in &river.cells {
            level = js_min(level, f64::from(heights[cell as usize]));
            heights[cell as usize] = level as f32;
        }
    }
    // Valleys and floodplains around the larger rivers: every cell takes the nearest wide river's bed.
    let mut plain = Floodplain { width_at: vec![0; total], nearest: vec![-1; total], distance: vec![f32::INFINITY; total], mw };
    for river in rivers {
        for (k, &cell) in river.cells.iter().enumerate() {
            let width = river.width[k];
            if radius_of(width) <= 0.0 {
                continue;
            }
            let cell = cell as usize;
            plain.width_at[cell] = width;
            plain.nearest[cell] = cell as i32;
            plain.distance[cell] = 0.0;
        }
    }
    for _pass in 0..2 {
        for y in 0..mh {
            for x in 0..mw {
                let cell = y * mw + x;
                if x > 0 {
                    plain.relax(cell, x, y, cell - 1);
                }
                if y > 0 {
                    plain.relax(cell, x, y, cell - mw);
                    if x > 0 {
                        plain.relax(cell, x, y, cell - mw - 1);
                    }
                    if x < mw - 1 {
                        plain.relax(cell, x, y, cell - mw + 1);
                    }
                }
            }
        }
        for y in (0..mh).rev() {
            for x in (0..mw).rev() {
                let cell = y * mw + x;
                if x < mw - 1 {
                    plain.relax(cell, x, y, cell + 1);
                }
                if y < mh - 1 {
                    plain.relax(cell, x, y, cell + mw);
                    if x < mw - 1 {
                        plain.relax(cell, x, y, cell + mw + 1);
                    }
                    if x > 0 {
                        plain.relax(cell, x, y, cell + mw - 1);
                    }
                }
            }
        }
    }
    for cell in 0..total {
        let source = plain.nearest[cell];
        if source < 0 || source as usize == cell || macro_relief.kind[cell] != LAND {
            continue;
        }
        let source = source as usize;
        let radius = radius_of(plain.width_at[source]);
        let d = f64::from(plain.distance[cell]);
        let flat = 0.45 * radius;
        let profile = if d <= flat { 0.12 * d } else { 0.12 * flat + 1.1 * (d - flat) };
        let target = f64::from(heights[source]) + profile;
        let height = f64::from(heights[cell]);
        if target < height {
            let weight = 1.0 - smoothstep((d - 0.6 * radius) / (0.4 * radius));
            heights[cell] = (height + (target - height) * weight) as f32;
        }
    }
    let mut valley = vec![0_u8; total];
    for (cell, value) in valley.iter_mut().enumerate() {
        if macro_relief.kind[cell] == LAND {
            *value = to_uint8(clamp(js_round((f64::from(before[cell]) - f64::from(heights[cell])) * 10.0), 0.0, 255.0));
        }
    }
    (heights, valley)
}

// ---------------------------------------------------------------------------------------------

/// Run the hydrology of the model on the macro relief. The macro heights are copied, never
/// modified in place. The TS `signal` checks are dropped: the engine has its own cancellation.
pub fn synthesize_hydrology(input: &HydrologyInput) -> Result<HydrologyResult, MapError> {
    let geography = input.geography;
    let macro_relief = input.macro_relief;
    let seed = input.seed;
    let mw = macro_relief.width;
    let mh = macro_relief.height;
    let total = mw * mh;
    let kind: &[u8] = &macro_relief.kind;
    let mut notes: Vec<HydrologyNote> = Vec::new();
    let rain: Vec<f32> = match input.rainfall {
        Some(rainfall) => (0..total).map(|cell| rainfall.get(cell).copied().unwrap_or(f32::NAN)).collect(),
        None => vec![1.0; total],
    };
    let mut heap = MinHeap::new(total);

    // Conditioned heights: a tiny hash jitter breaks ties so flat ground does not drain in straight lines.
    let jitter_seed = seed_from_string(seed, "hydrology-jitter");
    let mut conditioned = vec![0.0_f32; total];
    for (cell, value) in conditioned.iter_mut().enumerate() {
        if !is_land_cell(kind, cell) {
            continue;
        }
        let (x, y) = xy(cell, mw);
        *value = (f64::from(macro_relief.heights[cell]) + (hash01(jitter_seed, x as f64, y as f64) - 0.5) * 0.03) as f32;
    }
    let first = priority_flood(&conditioned, kind, mw, mh, None, &mut heap);

    // Lakes by cell, for sources and mouths.
    let mut lake_of = vec![0_i16; total];
    if !geography.lakes.is_empty() {
        let mut mask = vec![0_i16; total];
        for (index, lake) in geography.lakes.iter().enumerate() {
            let value = (index + 1) as i16;
            fill_area_strip(&lake.area, RasterGrid { width: mw, height: mh }, RowStrip { y0: 0, y1: mh }, &mut mask, value);
            let bounds = &lake.area.bounds;
            let x0 = js_max(0.0, (bounds.x0 * mw as f64).floor() - 1.0);
            let x1 = js_min(mw as f64 - 1.0, (bounds.x1 * mw as f64).ceil() + 1.0);
            let y0 = js_max(0.0, (bounds.y0 * mh as f64).floor() - 1.0);
            let y1 = js_min(mh as f64 - 1.0, (bounds.y1 * mh as f64).ceil() + 1.0);
            let mut y = y0;
            while y <= y1 {
                let mut x = x0;
                while x <= x1 {
                    let cell = y as usize * mw + x as usize;
                    if mask[cell] != 0 && kind[cell] == LAKE {
                        lake_of[cell] = value;
                    }
                    x += 1.0;
                }
                let row = y as i64 * mw as i64;
                typed_fill(&mut mask, 0, row + x0 as i64, row + x1 as i64 + 1);
                y += 1.0;
            }
        }
    }

    // Named rivers, parents first, each as a least-cost route over the conditioned heights.
    let mut occupant = vec![0_i16; total];
    let wander_seed = seed_from_string(seed, "river-wander");
    let wander: Vec<f32> = (0..total)
        .map(|cell| {
            let (x, y) = xy(cell, mw);
            let (x, y) = (x as f64, y as f64);
            (0.55 * noise2(wander_seed, x / 22.0, y / 22.0) + 0.45 * noise2(wander_seed + 1.0, x / 7.0, y / 7.0)) as f32
        })
        .collect();
    let mut router = Router::new(&first.filled, kind, &wander, mw, mh);
    let named = route_named_rivers(&mut NamedContext {
        geography,
        macro_relief,
        router: &mut router,
        occupant: &mut occupant,
        lake_of: &lake_of,
        flood: &first,
        conditioned: &conditioned,
        notes: &mut notes,
        seed,
        collect_unreachable: input.collect_unreachable,
    })?;

    // Burn the channels into the heights and flood again with the channels as outlets, so every
    // other cell drains either to the coast or into a channel.
    let mut channel = vec![0_u8; total];
    let mut burned = conditioned.clone();
    for route in &named {
        let mut level = f64::INFINITY;
        for &cell in &route.cells {
            let cell = cell as usize;
            level = js_min(f64::from(conditioned[cell]) - 0.4, level - 0.003);
            burned[cell] = level as f32;
            channel[cell] = 1;
        }
    }
    let second = priority_flood(&burned, kind, mw, mh, Some(&channel), &mut heap);
    let acc = accumulate(&second, &rain, kind);

    // Catchment along every named channel: its own cells, the cells draining into them and the
    // tributaries that join.
    let mut catchments: HashMap<&str, Vec<f32>> = HashMap::new();
    for route in named.iter().rev() {
        let mut values = vec![0.0_f32; route.cells.len()];
        let mut sum = 0.0;
        for (index, &cell) in route.cells.iter().enumerate() {
            sum += f64::from(acc[cell as usize]);
            for other in &named {
                if other.parent_id.as_deref() == Some(route.river.id.as_str())
                    && other.join_cell == cell
                    && let Some(child) = catchments.get(other.river.id.as_str())
                {
                    sum += child.last().map_or(f64::NAN, |&value| f64::from(value));
                }
            }
            values[index] = sum as f32;
        }
        catchments.insert(route.river.id.as_str(), values);
    }

    // The accumulation network.
    let named_pixels = named.iter().fold(0.0, |sum, route| sum + route.cells.len() as f64 * PIXELS_PER_CELL);
    let density = clamp(input.density.unwrap_or(DEFAULT_RIVER_DENSITY), 0.0, 0.05);
    let budget = js_max(0.0, js_min(RIVER_PIXEL_CAP as f64, density * input.land_pixels) - named_pixels);
    let stream =
        select_streams(&StreamInput { flood: &second, acc: &acc, kind, channel: &channel, budget_cells: budget / PIXELS_PER_CELL, count: input.count });

    let mut rivers: Vec<MacroRiver> = Vec::new();
    let mut river_index: HashMap<String, usize> = HashMap::new();
    for route in &named {
        let parent = route.parent_id.as_ref().and_then(|id| river_index.get(id)).map_or(-1, |&index| index as i32);
        river_index.insert(route.river.id.clone(), rivers.len());
        rivers.push(MacroRiver {
            id: route.river.id.clone(),
            name: route.river.name.clone(),
            named: true,
            cells: route.cells.clone(),
            parent,
            join_cell: route.join_cell,
            junction: if route.parent_id.is_none() { RiverJunctionKind::None } else { RiverJunctionKind::Tributary },
            size: route.river.size,
            ends_in: route.ends_in,
            catchment: catchments.get(route.river.id.as_str()).cloned().unwrap_or_default(),
            width: vec![0; route.cells.len()],
            order: 1,
            climb: route.climb,
        });
    }
    add_deltas(&mut rivers, &named, &mut DeltaContext { router: &mut router, occupant: &mut occupant, kind, mw, mh, notes: &mut notes });
    decompose_streams(
        &mut DecomposeInput {
            stream: &stream,
            flood: &second,
            acc: &acc,
            named: &named,
            river_index: &river_index,
            occupant: &mut occupant,
            kind,
            height: &conditioned,
            seed,
            mw,
            mh,
        },
        &mut rivers,
    );
    compute_widths(&mut rivers, stream.threshold);
    compute_orders(&mut rivers);
    let (heights, valley) = carve_valleys(macro_relief, &rivers);
    let mut estimated = 0.0;
    for river in &rivers {
        estimated += river.cells.len() as f64 * PIXELS_PER_CELL;
    }
    if estimated > RIVER_PIXEL_CAP as f64 * 1.15 {
        notes.push(note(
            "MAP_RIVER_DENSITY",
            HydrologySeverity::Warning,
            format!(
                "The river network is estimated at {} pixels, above the {RIVER_PIXEL_CAP} guard; the named rivers alone are this long",
                js_number(js_round(estimated))
            ),
            json!({ "estimatedPixels": json_number(js_round(estimated)) }),
        ));
    }
    let endorheic: Vec<&str> = geography
        .lakes
        .iter()
        .filter(|lake| lake.outflow_id.is_none() && geography.rivers.iter().all(|river| river_source_lake(river) != Some(lake.id.as_str())))
        .map(|lake| lake.id.as_str())
        .collect();
    if !endorheic.is_empty() {
        notes.push(note(
            "MAP_LAKE_ENDORHEIC",
            HydrologySeverity::Info,
            format!("{} lake(s) have no outflow river and keep their water: {}", endorheic.len(), endorheic[..endorheic.len().min(8)].join(", ")),
            json!({ "lakes": endorheic[..endorheic.len().min(50)] }),
        ));
    }
    Ok(HydrologyResult { heights, rivers, valley, estimated_pixels: estimated, notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::geography::{GeoPoint, GeographyFrame, LakeGameplay, LakeShape, LakeTag, ResolvedArea, ResolvedLake, RiverTag};

    const MW: usize = 48;
    const MH: usize = 36;

    fn frame() -> GeographyFrame {
        GeographyFrame { width: MW * 2, height: MH * 2 }
    }

    /// A dome island with a three-cell sea border, and optionally a lake disc.
    fn island(lake: Option<&ResolvedArea>) -> MacroRelief {
        let total = MW * MH;
        let mut kind = vec![SEA; total];
        let mut heights = vec![0.0_f32; total];
        for y in 3..MH - 3 {
            for x in 3..MW - 3 {
                let cell = y * MW + x;
                kind[cell] = LAND;
                let dx = x as f64 - MW as f64 / 2.0;
                let dy = y as f64 - MH as f64 / 2.0;
                let d = (dx * dx + dy * dy).sqrt() / 24.0;
                heights[cell] = (LAND_FLOOR + 40.0 * (1.0 - d).max(0.0)) as f32;
            }
        }
        if let Some(area) = lake {
            let mut mask = vec![0_u8; total];
            fill_area_strip(area, RasterGrid { width: MW, height: MH }, RowStrip { y0: 0, y1: MH }, &mut mask, 1);
            for cell in 0..total {
                if mask[cell] == 1 {
                    kind[cell] = LAKE;
                    heights[cell] = 0.0;
                }
            }
        }
        MacroRelief {
            width: MW,
            height: MH,
            kind,
            base: heights.clone(),
            heights,
            footprint: vec![0.0; total],
            snow_line: vec![255; total],
            crest: vec![0; total],
            barrier: vec![0; total],
            pass_cap: None,
            coast_cliff: None,
            range_footprint: None,
            ranges: Vec::new(),
            scale: 1.0,
        }
    }

    fn river(id: &str, source: ResolvedRiverEnd, mouth: ResolvedRiverEnd, size: f64, delta: bool) -> ResolvedRiver {
        ResolvedRiver {
            id: id.into(),
            kind: RiverTag,
            name: Some(format!("{id} river")),
            tags: Vec::new(),
            note: None,
            source,
            mouth,
            via: Vec::new(),
            size,
            delta,
            tributary_ids: Vec::new(),
            anchor_length: 0.0,
        }
    }

    fn input<'a>(geography: &'a ResolvedGeography, macro_relief: &'a MacroRelief) -> HydrologyInput<'a> {
        let land = macro_relief.kind.iter().filter(|&&k| k == LAND).count();
        HydrologyInput {
            geography,
            macro_relief,
            seed: 7.0,
            density: None,
            count: None,
            rainfall: None,
            land_pixels: (land * 4) as f64,
            collect_unreachable: false,
        }
    }

    fn adjacent(a: i32, b: i32) -> bool {
        let (ax, ay) = xy(a as usize, MW);
        let (bx, by) = xy(b as usize, MW);
        (ax - bx).abs() <= 1 && (ay - by).abs() <= 1 && a != b
    }

    #[test]
    fn js_min_and_max_let_nan_win_and_order_zeros() {
        assert!(js_min(1.0, f64::NAN).is_nan());
        assert!(js_max(f64::NAN, 1.0).is_nan());
        assert!(js_min(0.0, -0.0).is_sign_negative());
        assert!(js_max(-0.0, 0.0).is_sign_positive());
        assert_eq!(js_min(2.0, 3.0), 2.0);
        assert_eq!(js_max(2.0, 3.0), 3.0);
        assert!(js_less("a", "b") && !js_less("b", "a"));
    }

    #[test]
    fn slope_is_a_small_hashed_rise() {
        // `Math.imul(0 ^ 0x2545f491, 0x9e3779b1)` wraps like the u32 product.
        let mixed = 0x2545_f491_u32.wrapping_mul(0x9e37_79b1);
        assert_eq!(slope(0), 0.002 + 0.05 * (f64::from(mixed ^ (mixed >> 15)) / 4_294_967_296.0));
        for cell in 0..500 {
            let value = slope(cell);
            assert!((0.002..0.052).contains(&value));
        }
    }

    #[test]
    fn size_width_indexes_only_integral_sizes() {
        assert_eq!(size_width(0.0), 3.0);
        assert_eq!(size_width(5.0), 10.0);
        assert_eq!(size_width(2.5), 3.0);
        assert_eq!(size_width(6.0), 3.0);
        assert_eq!(radius_of(4), 0.0);
        assert_eq!(radius_of(7), 3.5);
    }

    #[test]
    fn priority_flood_drains_receivers_first() {
        let relief = island(None);
        let mut heap = MinHeap::new(4);
        let flood = priority_flood(&relief.heights, &relief.kind, MW, MH, None, &mut heap);
        let land = relief.kind.iter().filter(|&&k| k == LAND).count();
        assert_eq!(flood.count, land);
        let mut position = vec![usize::MAX; MW * MH];
        for (index, &cell) in flood.order[..flood.count].iter().enumerate() {
            position[cell as usize] = index;
        }
        for cell in 0..MW * MH {
            let receiver = flood.receiver[cell];
            if receiver >= 0 {
                assert!(position[receiver as usize] < position[cell]);
                assert!(adjacent(receiver, cell as i32));
                assert!(f64::from(flood.filled[cell]) >= f64::from(flood.filled[receiver as usize]));
            }
        }
        let rain = vec![1.0_f32; MW * MH];
        let acc = accumulate(&flood, &rain, &relief.kind);
        let outlets: f64 = (0..MW * MH).filter(|&c| relief.kind[c] == LAND && flood.receiver[c] < 0).map(|c| f64::from(acc[c])).sum();
        assert_eq!(outlets, land as f64);
    }

    #[test]
    fn router_finds_a_connected_route_and_avoids_occupied_cells() {
        let relief = island(None);
        let wander = vec![0.0_f32; MW * MH];
        let mut router = Router::new(&relief.heights, &relief.kind, &wander, MW, MH);
        let mut occupant = vec![0_i16; MW * MH];
        let start = 18 * MW + 6;
        let goal = 18 * MW + 40;
        // A wall of another river across the middle with a gap near the bottom.
        for y in 3..28 {
            occupant[y * MW + 24] = 5;
        }
        let found = router.route(&RouteSpec::goal(start, goal), &occupant).expect("a route around the wall");
        assert_eq!(found.cells.first(), Some(&(start as i32)));
        assert_eq!(found.cells.last(), Some(&(goal as i32)));
        assert_eq!(found.joined, -1);
        for pair in found.cells.windows(2) {
            assert!(adjacent(pair[0], pair[1]));
        }
        assert!(found.cells.iter().all(|&cell| occupant[cell as usize] == 0));
        // Closing the gap leaves no way across.
        for y in 28..MH {
            occupant[y * MW + 24] = 5;
        }
        assert!(router.route(&RouteSpec::goal(start, goal), &occupant).is_none());
    }

    #[test]
    fn widths_never_narrow_downstream_and_orders_count_tributaries() {
        let river = |id: &str, cells: Vec<i32>, parent: i32, join: i32, catchment: f32| MacroRiver {
            id: id.into(),
            name: None,
            named: false,
            width: vec![0; cells.len()],
            catchment: (0..cells.len()).map(|k| catchment * (k + 1) as f32).collect(),
            cells,
            parent,
            join_cell: join,
            junction: if parent < 0 { RiverJunctionKind::None } else { RiverJunctionKind::Tributary },
            size: 0.0,
            ends_in: if parent < 0 { RiverMouthKind::Sea } else { RiverMouthKind::River },
            order: 1,
            climb: 0.0,
        };
        let mut rivers = vec![river("main", (0..10).collect(), -1, -1, 2.0), river("side", (20..30).collect(), 0, 4, 40.0)];
        compute_widths(&mut rivers, 8.0);
        compute_orders(&mut rivers);
        for river in &rivers {
            assert!(river.width.windows(2).all(|w| w[0] <= w[1]));
            assert!(river.width.iter().all(|&w| (3..=11).contains(&w)));
        }
        let floor = *rivers[1].width.last().unwrap();
        assert!(rivers[0].width[4..].iter().all(|&w| w >= floor));
        assert_eq!(rivers[0].order, 2);
        assert_eq!(rivers[1].order, 1);
    }

    #[test]
    fn short_routes_keep_their_course() {
        let relief = island(None);
        let mut occupant = vec![0_i16; MW * MH];
        let cells: Vec<i32> = (6..20).map(|x| 18 * MW as i32 + x).collect();
        let mut context = MeanderContext { occupant: &mut occupant, kind: &relief.kind, height: &relief.heights, mw: MW, mh: MH, seed: 1.0, reserved: None };
        let (kept, changed) = meander_route(cells.clone(), 1, &mut context, "short");
        assert_eq!(kept, cells);
        assert!(!changed);
    }

    #[test]
    fn long_routes_bend_but_keep_their_ends_and_stay_connected() {
        let relief = island(None);
        let mut occupant = vec![0_i16; MW * MH];
        let cells: Vec<i32> = (4..44).map(|x| 18 * MW as i32 + x).collect();
        for &cell in &cells {
            occupant[cell as usize] = 1;
        }
        let mut context = MeanderContext { occupant: &mut occupant, kind: &relief.kind, height: &relief.heights, mw: MW, mh: MH, seed: 3.0, reserved: None };
        let (bent, changed) = meander_route(cells.clone(), 1, &mut context, "long");
        assert!(changed);
        assert_ne!(bent, cells);
        assert_eq!(bent[..4], cells[..4]);
        assert_eq!(bent.last(), cells.last());
        for pair in bent.windows(2) {
            assert!(adjacent(pair[0], pair[1]));
        }
        let mut unique = bent.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), bent.len());
        for (cell, &owner) in occupant.iter().enumerate() {
            assert_eq!(owner == 1, bent.contains(&(cell as i32)));
        }
    }

    #[test]
    fn a_named_river_runs_from_its_source_to_the_sea() {
        let relief = island(None);
        let mut geography = ResolvedGeography::empty(frame());
        geography.rivers.push(river("r1", ResolvedRiverEnd::Point { x: 0.5, y: 0.5 }, ResolvedRiverEnd::Sea { id: "ocean".into() }, 4.0, true));
        let result = synthesize_hydrology(&input(&geography, &relief)).expect("hydrology");
        let again = synthesize_hydrology(&input(&geography, &relief)).expect("hydrology");
        assert_eq!(result, again);
        let main = &result.rivers[0];
        assert_eq!(main.id, "r1");
        assert!(main.named);
        assert_eq!(main.ends_in, RiverMouthKind::Sea);
        assert_eq!(main.cells[0] as usize, (MH / 2) * MW + MW / 2);
        assert!(touches_water(&relief.kind, MW, MH, *main.cells.last().unwrap() as usize, i32::from(SEA)));
        for pair in main.cells.windows(2) {
            assert!(adjacent(pair[0], pair[1]));
        }
        assert!(main.width.windows(2).all(|w| w[0] <= w[1]));
        assert!(main.catchment.windows(2).all(|w| w[0] <= w[1]));
        for (index, river) in result.rivers.iter().enumerate() {
            assert_eq!(river.width.len(), river.cells.len());
            assert_eq!(river.catchment.len(), river.cells.len());
            assert!(river.parent < index as i32);
            if river.junction == RiverJunctionKind::Distributary {
                assert_eq!(river.parent, 0);
                assert!(river.id.starts_with("r1~delta"));
            }
        }
        for cell in 0..MW * MH {
            assert!(result.heights[cell] <= relief.heights[cell]);
            if relief.kind[cell] != LAND {
                assert_eq!(result.valley[cell], 0);
            }
        }
        let cells: usize = result.rivers.iter().map(|river| river.cells.len()).sum();
        assert_eq!(result.estimated_pixels, result.rivers.iter().fold(0.0, |sum, river| sum + river.cells.len() as f64 * PIXELS_PER_CELL));
        assert!(cells > 0);
    }

    #[test]
    fn a_river_ends_in_its_lake_and_an_undrained_lake_is_endorheic() {
        let area = ResolvedArea::disc(GeoPoint { x: 0.3, y: 0.5 }, 0.06, frame());
        let relief = island(Some(&area));
        let mut geography = ResolvedGeography::empty(frame());
        geography.lakes.push(ResolvedLake {
            id: "mere".into(),
            kind: LakeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area,
            shape: LakeShape::Disc,
            depth_class: "shallow".into(),
            outflow_id: None,
            gameplay: LakeGameplay::Lake,
            land_id: None,
        });
        geography.rivers.push(river(
            "r2",
            ResolvedRiverEnd::Point { x: 0.75, y: 0.5 },
            ResolvedRiverEnd::Lake { id: "mere".into(), x: 0.3, y: 0.5 },
            2.0,
            false,
        ));
        let result = synthesize_hydrology(&input(&geography, &relief)).expect("hydrology");
        let main = &result.rivers[0];
        assert_eq!(main.ends_in, RiverMouthKind::Lake);
        assert!(touches_water(&relief.kind, MW, MH, *main.cells.last().unwrap() as usize, i32::from(LAKE)));
        let note = result.notes.iter().find(|note| note.code == "MAP_LAKE_ENDORHEIC").expect("endorheic note");
        assert_eq!(note.message, "1 lake(s) have no outflow river and keep their water: mere");
        assert_eq!(note.details, Some(json!({ "lakes": ["mere"] })));
    }

    #[test]
    fn rivers_flowing_into_each_other_are_a_cycle() {
        let relief = island(None);
        let mut geography = ResolvedGeography::empty(frame());
        geography.rivers.push(river("a", ResolvedRiverEnd::Point { x: 0.4, y: 0.5 }, ResolvedRiverEnd::River { id: "b".into() }, 1.0, false));
        geography.rivers.push(river("b", ResolvedRiverEnd::Point { x: 0.6, y: 0.5 }, ResolvedRiverEnd::River { id: "a".into() }, 1.0, false));
        let error = synthesize_hydrology(&input(&geography, &relief)).unwrap_err();
        assert_eq!(error.code, "MAP_RIVER_CYCLE");
        assert_eq!(error.message, "Rivers flow into each other in a cycle");
        assert_eq!(error.details, json!({ "rivers": ["a", "b"] }));
    }

    #[test]
    fn a_source_that_is_neither_point_nor_lake_is_refused() {
        let relief = island(None);
        let mut geography = ResolvedGeography::empty(frame());
        geography.rivers.push(river("s", ResolvedRiverEnd::Sea { id: "ocean".into() }, ResolvedRiverEnd::Sea { id: "ocean".into() }, 1.0, false));
        let error = synthesize_hydrology(&input(&geography, &relief)).unwrap_err();
        assert_eq!(error.code, "MAP_RIVER_SOURCE_NOT_LAND");
        assert_eq!(error.message, "River s must start at a point or a lake");
    }

    #[test]
    fn unreachable_mouths_fail_or_become_one_error_note() {
        let relief = island(None);
        let mut geography = ResolvedGeography::empty(frame());
        geography.rivers.push(river(
            "lost",
            ResolvedRiverEnd::Point { x: 0.5, y: 0.5 },
            ResolvedRiverEnd::Lake { id: "none".into(), x: 0.1, y: 0.1 },
            3.0,
            false,
        ));
        geography.rivers.push(river("child", ResolvedRiverEnd::Point { x: 0.3, y: 0.3 }, ResolvedRiverEnd::River { id: "lost".into() }, 1.0, false));
        let error = synthesize_hydrology(&input(&geography, &relief)).unwrap_err();
        assert_eq!(error.code, UNREACHABLE_MOUTH);
        assert_eq!(error.message, "2 rivers cannot reach their mouths: lost, child; the details list each reason and divide");
        assert_eq!(error.details["riverId"], "lost");
        assert_eq!(error.details["reason"], "lake none is not reachable over land");
        assert_eq!(error.details["rivers"][1], json!({ "riverId": "child", "reason": "its mouth river lost cannot be routed", "blockedBy": "lost" }));

        let mut collecting = input(&geography, &relief);
        collecting.collect_unreachable = true;
        let result = synthesize_hydrology(&collecting).expect("collected");
        let note = result.notes.iter().find(|note| note.code == UNREACHABLE_MOUTH).expect("error note");
        assert_eq!(note.severity, HydrologySeverity::Error);
        assert_eq!(note.message, error.message);
        assert!(result.rivers.iter().all(|river| !river.named));
    }

    #[test]
    fn a_zero_count_keeps_only_the_named_rivers() {
        let relief = island(None);
        let mut geography = ResolvedGeography::empty(frame());
        geography.rivers.push(river("r1", ResolvedRiverEnd::Point { x: 0.5, y: 0.5 }, ResolvedRiverEnd::Sea { id: "ocean".into() }, 2.0, false));
        let mut none = input(&geography, &relief);
        none.count = Some(0.0);
        let result = synthesize_hydrology(&none).expect("hydrology");
        assert_eq!(result.rivers.len(), 1);
        assert_eq!(result.rivers[0].id, "r1");
    }
}
