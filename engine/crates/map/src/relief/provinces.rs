//! Ported from `src/hoi4_agent_tools/map/world-provinces.ts` (`generateWorldProvinces`, `assembleWorldProvinces`,
//! `assertProvinceMaskFeasible` and every helper). The file depends on nothing outside itself besides `ServiceError`,
//! which is `MapError` here. `generate_land_provinces` is a Rust-only window entry over the same internals for
//! `add_landmass`; it does not change `generate_world_provinces`.

use serde_json::{Value, json};

use crate::model::MapError;

/// The native map size limit the province partition accepts.
const MAP_PIXEL_LIMIT: usize = 13_238_272;
/// The engine's province cap.
const PROVINCE_LIMIT: usize = 65_000;
/// The smallest province the finishing passes keep where the mask allows.
const MIN_PROVINCE_PIXELS: usize = 20;
/// No part yet (`-1` in the TS `Int32Array`).
const NONE: usize = usize::MAX;

#[derive(Clone, Copy, Debug)]
pub struct WorldProvinceInput<'a> {
    pub width: usize,
    pub height: usize,
    pub seed: i64,
    /// 0 = sea, 1 = land, 2 = lake; the mask is preserved exactly.
    pub kind: &'a [u8],
    pub elevation: &'a [f32],
    pub moisture: &'a [f32],
    pub land_province_pixels: f64,
    pub sea_province_pixels: f64,
}

/// The part of the input the shared finishing passes need: the exact land, sea and lake mask.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProvinceGeometryInput<'a> {
    pub width: usize,
    pub height: usize,
    /// 0 = sea, 1 = land, 2 = lake; the mask is preserved exactly.
    pub kind: &'a [u8],
    /// Optional group per pixel (a geography region, say). The finishing passes merge and move pixels
    /// inside one group whenever they can and cross a group border only when the engine rules leave
    /// no other repair. Without it they behave exactly as the legacy partition always did.
    pub group: Option<&'a [u16]>,
    /// Optional line pixels (a river, a wall). Slivers are absorbed across a line only when no
    /// neighbour on their own side can take them.
    pub line: Option<&'a [u8]>,
    /// Optional side of the nearest wall line per pixel (`WALL_SIDE` of the partition fields: 0
    /// none, 1 and 2 the two sides, 3 on the line). Slivers and four-province corners are repaired
    /// across a wall only when nothing else can repair them, so a wall's provinces stay on their
    /// own side.
    pub wall_side: Option<&'a [u8]>,
}

/// Provinces numbered by their first pixel. `neighbors` is an insertion-ordered set per province (a JS `Set`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldProvinces {
    pub pixel: Vec<i32>,
    pub kind: Vec<u8>,
    pub size: Vec<usize>,
    pub sum_x: Vec<u64>,
    pub sum_y: Vec<u64>,
    pub neighbors: Vec<Vec<usize>>,
}

/// The full map a province window lies in (Rust-only, for `generate_land_provinces`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvinceExtent {
    pub width: usize,
    pub height: usize,
}

/// The size the window-relative limits are taken from: the sampling cell cap (`/ 20`) and the native
/// province bounding box (`/ 8`). `generate_world_provinces` and `assemble_world_provinces` use the
/// partitioned raster itself, exactly as the TS does.
#[derive(Clone, Copy, Debug)]
struct Extent {
    width: usize,
    height: usize,
}

impl Extent {
    /// `Math.max(1, Math.floor(width / 8))`, the integer form of `connectedParts` and `merge`.
    fn box_x(self) -> i64 {
        (self.width / 8).max(1) as i64
    }

    fn box_y(self) -> i64 {
        (self.height / 8).max(1) as i64
    }

    /// `maxX - minX + 1 > width / 8 || maxY - minY + 1 > height / 8`, the float form of the pixel moves.
    fn exceeded_by(self, span_x: i64, span_y: i64) -> bool {
        span_x as f64 > self.width as f64 / 8.0 || span_y as f64 > self.height as f64 / 8.0
    }
}

/// True when two pixels lie on different sides of a wall line (or one on it).
fn across_wall(input: &ProvinceGeometryInput, p: usize, q: usize) -> bool {
    let Some(side) = input.wall_side else {
        return false;
    };
    let a = side[p];
    let b = side[q];
    a != 0 && b != 0 && a != b
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RepairStage {
    same_group: bool,
    avoid_line: bool,
    avoid_wall: bool,
}

/// Repair stages, strictest first; with a wall side field every stage but a last fallback keeps to its side.
fn repair_stages(input: &ProvinceGeometryInput) -> Vec<RepairStage> {
    let mut stages: Vec<(bool, bool)> = Vec::new();
    if input.group.is_some() && input.line.is_some() {
        stages.push((true, true));
    }
    if input.line.is_some() {
        stages.push((false, true));
    }
    if input.group.is_some() {
        stages.push((true, false));
    }
    stages.push((false, false));
    if input.wall_side.is_none() {
        return stages.into_iter().map(|(same_group, avoid_line)| RepairStage { same_group, avoid_line, avoid_wall: false }).collect();
    }
    let mut result: Vec<RepairStage> = stages.into_iter().map(|(same_group, avoid_line)| RepairStage { same_group, avoid_line, avoid_wall: true }).collect();
    result.push(RepairStage { same_group: false, avoid_line: false, avoid_wall: false });
    result
}

fn invalid(message: &str) -> MapError {
    MapError::plain("MAP_WORLD_INVALID_PROVINCES", message)
}

/// A JS number as JSON: an integral value prints without a fraction, as `JSON.stringify` does.
fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 { json!(value as i64) } else { json!(value) }
}

/// `Math.round`: half rounds up, also for negative values.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn hash(seed: i32, value: i32) -> f64 {
    let mut n = (seed ^ value).wrapping_mul(0x45d9f3b);
    n = (n ^ ((n as u32) >> 16) as i32).wrapping_mul(0x45d9f3b);
    ((n ^ ((n as u32) >> 16) as i32) as u32) as f64 / 4_294_967_296.0
}

fn circular_delta(x: f64, origin: f64, width: f64) -> f64 {
    x - origin - js_round((x - origin) / width) * width
}

struct SeedGrid {
    cell: usize,
    columns: usize,
    rows: usize,
    bins: Vec<Vec<usize>>,
    x: Vec<usize>,
    y: Vec<usize>,
}

/// Extra land sites a sampling box gets from its mean height and wetness, before rounding.
fn land_density(relief: f64, wet: f64) -> f64 {
    relief.max(0.0) * 1.3 + wet.max(0.0)
}

/// Jittered sites use ordinary Euclidean distance, rather than cardinal flood distance.
/// Additional sites in elevated/wet land give those areas a denser, varied partition; the
/// sampling box grows by the mean of those extras, so they redistribute provinces instead of
/// adding to the requested `land_province_pixels`. Lakes take the sea target.
/// Each occupied sampling box has a site, including thin coasts and small islands.
fn sites(input: &WorldProvinceInput, wanted: u8, extent: Extent) -> SeedGrid {
    let WorldProvinceInput { width, height, kind, elevation, moisture, .. } = *input;
    let seed = input.seed as i32;
    let target = if wanted == 1 { input.land_province_pixels } else { input.sea_province_pixels };
    let mut extras = 0.0;
    let mut pixels = 0usize;
    if wanted == 1 {
        for p in 0..kind.len() {
            if kind[p] != 1 {
                continue;
            }
            pixels += 1;
            extras += f64::min(2.0, land_density(f64::from(elevation[p]), f64::from(moisture[p])));
        }
    }
    let mean_extra = if pixels == 0 { 0.0 } else { extras / pixels as f64 };
    let cap = (target * (1.0 + mean_extra)).sqrt().min(extent.width as f64 / 20.0).min(extent.height as f64 / 20.0);
    let cell = f64::max(2.0, cap.floor()) as usize;
    let columns = width.div_ceil(cell);
    let rows = height.div_ceil(cell);
    let mut result = SeedGrid { cell, columns, rows, bins: vec![Vec::new(); columns * rows], x: Vec::new(), y: Vec::new() };
    let wanted_i = i32::from(wanted);
    for by in 0..rows {
        for bx in 0..columns {
            let bin = by * columns + bx;
            let mut choices = [NONE; 3];
            let mut scores = [f64::INFINITY; 3];
            let mut count = 0usize;
            let mut relief = 0.0;
            let mut wet = 0.0;
            for y in by * cell..height.min((by + 1) * cell) {
                for x in bx * cell..width.min((bx + 1) * cell) {
                    let p = y * width + x;
                    if kind[p] != wanted {
                        continue;
                    }
                    count += 1;
                    relief += f64::from(elevation[p]);
                    wet += f64::from(moisture[p]);
                    // Independent reservoir scores avoid a preferred corner or row direction.
                    for slot in 0..3 {
                        let score = hash(seed ^ (wanted_i * 0x193) ^ (slot as i32 * 0x7919), p as i32);
                        if score < scores[slot] {
                            scores[slot] = score;
                            choices[slot] = p;
                        }
                    }
                }
            }
            if count == 0 {
                continue;
            }
            let density = if wanted == 1 { land_density(relief / count as f64, wet / count as f64) } else { 0.0 };
            let extra = f64::min(2.0, (density + hash(seed, bin as i32 + wanted_i * 7717)).floor()) as usize;
            let mut used: Vec<usize> = Vec::with_capacity(3);
            for &p in choices.iter().take(extra + 1) {
                if used.contains(&p) {
                    continue;
                }
                used.push(p);
                result.bins[bin].push(result.x.len());
                result.x.push(p % width);
                result.y.push(p / width);
            }
        }
    }
    result
}

fn nearest_partition(input: &WorldProvinceInput, extent: Extent) -> Result<Vec<i32>, MapError> {
    let WorldProvinceInput { width, height, kind, .. } = *input;
    let seed = input.seed as i32;
    let mut output = vec![0i32; width * height];
    let mut offset = 0usize;
    for wanted in 0u8..3 {
        let grid = sites(input, wanted, extent);
        if grid.x.is_empty() {
            continue;
        }
        let SeedGrid { cell, columns, rows, .. } = grid;
        let mut candidates: Vec<Vec<usize>> = Vec::with_capacity(columns * rows);
        // Bounded candidate lists keep the per-pixel work independent of province count.
        for by in 0..rows as i64 {
            for bx in 0..columns as i64 {
                let mut list: Vec<usize> = Vec::new();
                let mut visited: Vec<usize> = Vec::with_capacity(49);
                for dy in -3i64..=3 {
                    if by + dy < 0 || by + dy >= rows as i64 {
                        continue;
                    }
                    for dx in -3i64..=3 {
                        let column = (bx + dx + columns as i64 * 4) % columns as i64;
                        let bin = ((by + dy) * columns as i64 + column) as usize;
                        if visited.contains(&bin) {
                            continue;
                        }
                        visited.push(bin);
                        list.extend_from_slice(&grid.bins[bin]);
                    }
                }
                candidates.push(list);
            }
        }
        let w = width as f64;
        let cell_f = cell as f64;
        let phase = hash(seed, i32::from(wanted) + 337) * std::f64::consts::PI * 2.0;
        let cycles = f64::max(1.0, js_round(w / (cell_f * 7.0)));
        let sx: Vec<f64> = (0..width).map(|x| (x as f64 / w * std::f64::consts::PI * 2.0 * cycles + phase).sin()).collect();
        let cx: Vec<f64> = (0..width).map(|x| (x as f64 / w * std::f64::consts::PI * 2.0 * (cycles + 1.0) + phase).cos()).collect();
        for y in 0..height {
            let yf = y as f64;
            let sy = (yf / (cell_f * 4.3) + phase).sin();
            let cy = (yf / (cell_f * 5.1) - phase).cos();
            for x in 0..width {
                let p = y * width + x;
                if kind[p] != wanted {
                    continue;
                }
                let qx = x as f64 + cell_f * 0.55 * sx[x] * sy;
                let qy = yf + cell_f * 0.55 * cx[x] * cy;
                let list = &candidates[(y / cell) * columns + x / cell];
                let mut best = NONE;
                let mut distance = f64::INFINITY;
                for &id in list {
                    let dx = circular_delta(grid.x[id] as f64, qx, w);
                    let dy = grid.y[id] as f64 - qy;
                    let d = dx * dx + dy * dy;
                    if d < distance {
                        distance = d;
                        best = id;
                    }
                }
                if best == NONE {
                    return Err(invalid("An occupied sampling box has no province site"));
                }
                output[p] = (offset + best) as i32;
            }
        }
        offset += grid.x.len();
    }
    Ok(output)
}

struct Parts {
    pixel: Vec<usize>,
    parent: Vec<usize>,
    size: Vec<usize>,
    kind: Vec<u8>,
    origin: Vec<i64>,
    min_x: Vec<i64>,
    max_x: Vec<i64>,
    min_y: Vec<i64>,
    max_y: Vec<i64>,
    /// The group of the pixel a part started from; empty without `ProvinceGeometryInput::group`.
    group: Vec<u16>,
}

/// Split disconnected Voronoi pieces and any unusually long coastal cells in one scan.
fn connected_parts(input: &ProvinceGeometryInput, labels: &[i32], extent: Extent) -> Parts {
    let ProvinceGeometryInput { width, kind, .. } = *input;
    let total = labels.len();
    let mut queue = vec![0usize; total];
    let mut parts = Parts {
        pixel: vec![NONE; total],
        parent: Vec::new(),
        size: Vec::new(),
        kind: Vec::new(),
        origin: Vec::new(),
        min_x: Vec::new(),
        max_x: Vec::new(),
        min_y: Vec::new(),
        max_y: Vec::new(),
        group: Vec::new(),
    };
    let limit_x = extent.box_x();
    let limit_y = extent.box_y();
    for start in 0..total {
        if parts.pixel[start] != NONE {
            continue;
        }
        let id = parts.parent.len();
        parts.parent.push(id);
        parts.kind.push(kind[start]);
        if let Some(group) = input.group {
            parts.group.push(group[start]);
        }
        let origin = (start % width) as i64;
        let mut min_x = 0i64;
        let mut max_x = 0i64;
        let mut min_y = (start / width) as i64;
        let mut max_y = min_y;
        let mut head = 0usize;
        let mut tail = 1usize;
        queue[0] = start;
        parts.pixel[start] = id;
        while head < tail {
            let current = queue[head];
            head += 1;
            let x = current % width;
            let c = current as i64;
            let next = [if x > 0 { c - 1 } else { -1 }, if x + 1 < width { c + 1 } else { -1 }, c - width as i64, c + width as i64];
            for p in next {
                if p < 0 || p as usize >= total {
                    continue;
                }
                let p = p as usize;
                if parts.pixel[p] != NONE || labels[p] != labels[start] {
                    continue;
                }
                let px = (p % width) as i64 - origin;
                let py = (p / width) as i64;
                let nx = min_x.min(px);
                let xx = max_x.max(px);
                let ny = min_y.min(py);
                let xy = max_y.max(py);
                if xx - nx + 1 > limit_x || xy - ny + 1 > limit_y {
                    continue;
                }
                min_x = nx;
                max_x = xx;
                min_y = ny;
                max_y = xy;
                parts.pixel[p] = id;
                queue[tail] = p;
                tail += 1;
            }
        }
        parts.size.push(tail);
        parts.origin.push(origin);
        parts.min_x.push(min_x);
        parts.max_x.push(max_x);
        parts.min_y.push(min_y);
        parts.max_y.push(max_y);
    }
    parts
}

fn root(parts: &mut Parts, mut id: usize) -> usize {
    let mut r = id;
    while parts.parent[r] != r {
        r = parts.parent[r];
    }
    while parts.parent[id] != id {
        let next = parts.parent[id];
        parts.parent[id] = r;
        id = next;
    }
    r
}

fn merge(parts: &mut Parts, a: usize, b: usize, extent: Extent, same_group: bool) -> bool {
    let a = root(parts, a);
    let b = root(parts, b);
    if a == b {
        return true;
    }
    if parts.kind[a] != parts.kind[b] {
        return false;
    }
    if same_group && parts.group[a] != parts.group[b] {
        return false;
    }
    let shift = parts.origin[b] - parts.origin[a];
    let min_x = parts.min_x[a].min(parts.min_x[b] + shift);
    let max_x = parts.max_x[a].max(parts.max_x[b] + shift);
    let min_y = parts.min_y[a].min(parts.min_y[b]);
    let max_y = parts.max_y[a].max(parts.max_y[b]);
    if max_x - min_x + 1 > extent.box_x() {
        return false;
    }
    if max_y - min_y + 1 > extent.box_y() {
        return false;
    }
    parts.parent[b] = a;
    parts.size[a] += parts.size[b];
    parts.size[b] = 0;
    parts.min_x[a] = min_x;
    parts.max_x[a] = max_x;
    parts.min_y[a] = min_y;
    parts.max_y[a] = max_y;
    true
}

/// True when the line field marks either pixel; only called in stages that avoid lines, which exist only with a line field.
fn on_line(input: &ProvinceGeometryInput, p: usize, q: usize) -> bool {
    input.line.is_some_and(|line| line[p] != 0 || line[q] != 0)
}

fn absorb_slivers(input: &ProvinceGeometryInput, parts: &mut Parts, extent: Extent) {
    let width = input.width;
    // Every successful operation removes a whole connected component. The scan is
    // repeated because a previously isolated fragment may become mergeable afterwards. With groups
    // or lines, the first stages merge inside a group and not across a line, and the last stage
    // takes what is left.
    for RepairStage { same_group, avoid_line, avoid_wall } in repair_stages(input) {
        for _pass in 0..4 {
            let mut changed = false;
            for p in 0..parts.pixel.len() {
                let x = p % width;
                let adjacent = [if x + 1 < width { p + 1 } else { p + 1 - width }, p + width];
                for q in adjacent {
                    if q >= parts.pixel.len() {
                        continue;
                    }
                    if avoid_line && on_line(input, p, q) {
                        continue;
                    }
                    if avoid_wall && across_wall(input, p, q) {
                        continue;
                    }
                    let a = root(parts, parts.pixel[p]);
                    let b = root(parts, parts.pixel[q]);
                    if a == b || (parts.size[a] >= MIN_PROVINCE_PIXELS && parts.size[b] >= MIN_PROVINCE_PIXELS) {
                        continue;
                    }
                    if merge(parts, a, b, extent, same_group) {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

/// Removing a pixel may not cut its donor; verify the donor's local four-way paths.
fn removable(parts: &mut Parts, p: usize, width: usize, height: usize) -> bool {
    let owner = root(parts, parts.pixel[p]);
    if parts.size[owner] <= MIN_PROVINCE_PIXELS {
        return false;
    }
    let x = (p % width) as i64;
    let y = (p / width) as i64;
    let mut cells = [false; 9];
    for dy in -1i64..=1 {
        if y + dy < 0 || y + dy >= height as i64 {
            continue;
        }
        for dx in -1i64..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let q = ((y + dy) * width as i64 + (x + dx + width as i64) % width as i64) as usize;
            if root(parts, parts.pixel[q]) == owner {
                cells[((dy + 1) * 3 + dx + 1) as usize] = true;
            }
        }
    }
    let cardinal: Vec<usize> = [1usize, 3, 5, 7].into_iter().filter(|&i| cells[i]).collect();
    if cardinal.len() < 2 {
        return true;
    }
    let mut visited = [false; 9];
    let mut stack = vec![cardinal[0]];
    visited[cardinal[0]] = true;
    while let Some(i) = stack.pop() {
        let i = i as i64;
        for j in [if i % 3 > 0 { i - 1 } else { -1 }, if i % 3 < 2 { i + 1 } else { -1 }, i - 3, i + 3] {
            if !(0..9).contains(&j) || !cells[j as usize] || visited[j as usize] {
                continue;
            }
            visited[j as usize] = true;
            stack.push(j as usize);
        }
    }
    cardinal.iter().all(|&i| visited[i])
}

/// Grow a small fragment from removable neighboring cells when whole-province unions exceed bounds.
fn rebalance_slivers(input: &ProvinceGeometryInput, parts: &mut Parts, extent: Extent) {
    let ProvinceGeometryInput { width, height, kind, .. } = *input;
    // A JS `Map` from fragment root to its pixels, in insertion order.
    let mut slot = vec![NONE; parts.parent.len()];
    let mut fragments: Vec<(usize, Vec<usize>)> = Vec::new();
    for p in 0..parts.pixel.len() {
        let id = root(parts, parts.pixel[p]);
        if parts.size[id] >= MIN_PROVINCE_PIXELS {
            continue;
        }
        if slot[id] == NONE {
            slot[id] = fragments.len();
            fragments.push((id, Vec::new()));
        }
        fragments[slot[id]].1.push(p);
    }
    for (id, cells) in &mut fragments {
        let id = *id;
        while parts.size[id] < MIN_PROVINCE_PIXELS {
            let mut moved = false;
            for k in 0..cells.len() {
                let p = cells[k];
                let x = p % width;
                let pi = p as i64;
                for q in [if x > 0 { pi - 1 } else { -1 }, if x + 1 < width { pi + 1 } else { -1 }, pi - width as i64, pi + width as i64] {
                    if q < 0 || q as usize >= kind.len() {
                        continue;
                    }
                    let q = q as usize;
                    if kind[q] != kind[p] || across_wall(input, p, q) {
                        continue;
                    }
                    let donor = root(parts, parts.pixel[q]);
                    if donor == id || parts.size[donor] <= MIN_PROVINCE_PIXELS || !removable(parts, q, width, height) {
                        continue;
                    }
                    let dx = (q % width) as i64 - parts.origin[id];
                    let y = (q / width) as i64;
                    let min_x = parts.min_x[id].min(dx);
                    let max_x = parts.max_x[id].max(dx);
                    let min_y = parts.min_y[id].min(y);
                    let max_y = parts.max_y[id].max(y);
                    if extent.exceeded_by(max_x - min_x + 1, max_y - min_y + 1) {
                        continue;
                    }
                    parts.pixel[q] = id;
                    parts.size[id] += 1;
                    parts.size[donor] -= 1;
                    parts.min_x[id] = min_x;
                    parts.max_x[id] = max_x;
                    parts.min_y[id] = min_y;
                    parts.max_y[id] = max_y;
                    cells.push(q);
                    moved = true;
                    break;
                }
                if moved {
                    break;
                }
            }
            if !moved {
                break;
            }
        }
    }
}

const EDGES: [(usize, usize); 4] = [(0, 1), (0, 2), (1, 3), (2, 3)];
/// `edges.flatMap(([i, j]) => [[i, j], [j, i]])`.
const DIRECTED_EDGES: [(usize, usize); 8] = [(0, 1), (1, 0), (0, 2), (2, 0), (1, 3), (3, 1), (2, 3), (3, 2)];

fn repair_crossings(input: &ProvinceGeometryInput, parts: &mut Parts, extent: Extent) -> Result<(), MapError> {
    let ProvinceGeometryInput { width, height, kind, .. } = *input;
    let stages = repair_stages(input);
    for _pass in 0..12 {
        let mut changed = false;
        for y in 0..height.saturating_sub(1) {
            for x in 0..width {
                let a = y * width + x;
                let b = y * width + (x + 1) % width;
                let corners = [a, b, a + width, b + width];
                let ids = corners.map(|p| root(parts, parts.pixel[p]));
                let distinct = (0..4).all(|i| (i + 1..4).all(|j| ids[i] != ids[j]));
                if !distinct {
                    continue;
                }
                let mut repaired = false;
                // Whole-cell unions cannot introduce crossings or disconnected provinces. With groups or
                // lines, the repairs inside one group and not across a line come first.
                for &RepairStage { same_group, avoid_line, avoid_wall } in &stages {
                    for (i, j) in EDGES {
                        if avoid_line && on_line(input, corners[i], corners[j]) {
                            continue;
                        }
                        if avoid_wall && across_wall(input, corners[i], corners[j]) {
                            continue;
                        }
                        if merge(parts, ids[i], ids[j], extent, same_group) {
                            repaired = true;
                            break;
                        }
                    }
                    if repaired {
                        break;
                    }
                    for (i, j) in DIRECTED_EDGES {
                        let p = corners[i];
                        let q = corners[j];
                        if avoid_line && on_line(input, p, q) {
                            continue;
                        }
                        if avoid_wall && across_wall(input, p, q) {
                            continue;
                        }
                        if kind[p] != kind[q] || !removable(parts, p, width, height) {
                            continue;
                        }
                        if same_group {
                            let from = root(parts, ids[i]);
                            let to = root(parts, ids[j]);
                            if parts.group[from] != parts.group[to] {
                                continue;
                            }
                        }
                        let target = ids[j];
                        let dx = (p % width) as i64 - parts.origin[target];
                        let py = (p / width) as i64;
                        let min_x = parts.min_x[target].min(dx);
                        let max_x = parts.max_x[target].max(dx);
                        let min_y = parts.min_y[target].min(py);
                        let max_y = parts.max_y[target].max(py);
                        if extent.exceeded_by(max_x - min_x + 1, max_y - min_y + 1) {
                            continue;
                        }
                        parts.pixel[p] = target;
                        parts.size[target] += 1;
                        parts.size[ids[i]] -= 1;
                        parts.min_x[target] = min_x;
                        parts.max_x[target] = max_x;
                        parts.min_y[target] = min_y;
                        parts.max_y[target] = max_y;
                        repaired = true;
                        break;
                    }
                    if repaired {
                        break;
                    }
                }
                if !repaired {
                    return Err(MapError::new(
                        "MAP_WORLD_UNREPRESENTABLE_TOPOLOGY",
                        "The exact land/sea/lake mask cannot resolve a four-province corner while preserving connected provinces and size limits",
                        json!({ "x": x, "y": y }),
                    ));
                }
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
    }
    Err(MapError::plain("MAP_WORLD_UNREPRESENTABLE_TOPOLOGY", "Province corner repair did not converge"))
}

/// Refuse a mask that needs more provinces than the engine tolerates before any site is built:
/// a singleton component of one kind necessarily needs its own province, which is an inexpensive
/// lower bound for a hostile fragmented mask.
pub fn assert_province_mask_feasible(input: &ProvinceGeometryInput) -> Result<(), MapError> {
    let ProvinceGeometryInput { width, kind, .. } = *input;
    let total = width * input.height;
    // `kind[i]` reads `undefined` past the end in TS; `get` keeps that comparison instead of panicking.
    let at = |i: usize| kind.get(i);
    let mut isolated = 0usize;
    for p in 0..total {
        let x = p % width;
        let left = if x > 0 { p - 1 } else { p + width - 1 };
        let right = if x + 1 < width { p + 1 } else { p + 1 - width };
        if at(left) != at(p) && at(right) != at(p) && (p < width || at(p - width) != at(p)) && (p + width >= total || at(p + width) != at(p)) {
            isolated += 1;
        }
    }
    if isolated > PROVINCE_LIMIT {
        return Err(MapError::new(
            "MAP_WORLD_TOO_MANY_PROVINCES",
            "The kind mask requires more than 65,000 isolated provinces",
            json!({ "isolated": isolated }),
        ));
    }
    Ok(())
}

/// Turn one label per pixel into provinces: split disconnected and over-wide parts, absorb slivers,
/// keep every province at least 20 pixels where the mask allows, repair four-province corners and
/// number the provinces by their first pixel. Both partitions finish through this function, so the
/// engine rules (connected provinces, the bounding box limit, no X crossing, the 65,000 cap) hold
/// whichever one made the labels.
///
/// Rust-only guard: the fields must be `width * height` long (TS reads `undefined` past a short field).
pub fn assemble_world_provinces(input: &ProvinceGeometryInput, labels: &[i32]) -> Result<WorldProvinces, MapError> {
    assemble(input, labels, Extent { width: input.width, height: input.height })
}

fn assemble(input: &ProvinceGeometryInput, labels: &[i32], extent: Extent) -> Result<WorldProvinces, MapError> {
    let ProvinceGeometryInput { width, height, kind, .. } = *input;
    let total = width * height;
    let lengths_match = kind.len() == total
        && labels.len() == total
        && input.group.is_none_or(|field| field.len() == total)
        && input.line.is_none_or(|field| field.len() == total)
        && input.wall_side.is_none_or(|field| field.len() == total);
    if !lengths_match {
        return Err(invalid("Province fields must match the map dimensions"));
    }
    let mut parts = connected_parts(input, labels, extent);
    absorb_slivers(input, &mut parts, extent);
    rebalance_slivers(input, &mut parts, extent);
    repair_crossings(input, &mut parts, extent)?;
    let mut result = WorldProvinces { pixel: vec![0; total], kind: Vec::new(), size: Vec::new(), sum_x: Vec::new(), sum_y: Vec::new(), neighbors: Vec::new() };
    let mut ids = vec![NONE; parts.parent.len()];
    let mut local_same_kind_neighbor = vec![false; parts.parent.len()];
    for (p, &pixel_kind) in kind.iter().enumerate() {
        let start = parts.pixel[p];
        let owner = root(&mut parts, start);
        let mut id = ids[owner];
        if id == NONE {
            id = result.kind.len();
            ids[owner] = id;
            result.kind.push(pixel_kind);
            result.size.push(0);
            result.sum_x.push(0);
            result.sum_y.push(0);
            result.neighbors.push(Vec::new());
        }
        result.pixel[p] = id as i32;
        result.size[id] += 1;
        result.sum_x[id] += (p % width) as u64;
        result.sum_y[id] += (p / width) as u64;
    }
    for p in 0..total {
        let id = result.pixel[p] as usize;
        let x = p % width;
        for q in [if x + 1 < width { p + 1 } else { p + 1 - width }, p + width] {
            if q >= total {
                continue;
            }
            let other = result.pixel[q] as usize;
            if other == id {
                continue;
            }
            if !result.neighbors[id].contains(&other) {
                result.neighbors[id].push(other);
            }
            if !result.neighbors[other].contains(&id) {
                result.neighbors[other].push(id);
            }
            if (q == p + width || x + 1 < width) && result.kind[id] == result.kind[other] {
                local_same_kind_neighbor[id] = true;
                local_same_kind_neighbor[other] = true;
            }
        }
    }
    if result.kind.len() > PROVINCE_LIMIT {
        return Err(MapError::new(
            "MAP_WORLD_TOO_MANY_PROVINCES",
            "The world exceeds 65,000 provinces; raise the province target areas or simplify fragmented coastlines",
            json!({ "provinces": result.kind.len() }),
        ));
    }
    for (id, &province_size) in result.size.iter().enumerate() {
        if province_size >= MIN_PROVINCE_PIXELS {
            continue;
        }
        // A tiny component cut by the map seam has the same exception as an isolated tiny island:
        // its only same-kind neighbor may be across the seam, where a native bounding box cannot merge.
        if local_same_kind_neighbor[id] {
            let size = result.size[id] as f64;
            return Err(MapError::new(
                "MAP_WORLD_UNREPRESENTABLE_TOPOLOGY",
                "The exact kind mask leaves a province smaller than 20 pixels that cannot merge within the province extent limits",
                json!({
                    "province": id,
                    "pixels": result.size[id],
                    "kind": result.kind[id],
                    "x": number(result.sum_x[id] as f64 / size),
                    "y": number(result.sum_y[id] as f64 / size),
                }),
            ));
        }
    }
    Ok(result)
}

/// The argument checks of `generateWorldProvinces`. Integer dimensions and the typed-array kinds are guaranteed
/// by the Rust types; the seed is an `i64` checked against the safe-integer range.
fn validate(input: &WorldProvinceInput) -> Result<(), MapError> {
    let WorldProvinceInput { width, height, kind, elevation, moisture, seed, .. } = *input;
    if width < 16 || height < 16 {
        return Err(invalid("Province dimensions must be integers of at least 16 pixels"));
    }
    let total = match width.checked_mul(height) {
        Some(total) if total <= MAP_PIXEL_LIMIT => total,
        _ => return Err(invalid("Province dimensions exceed the 13,238,272-pixel map limit")),
    };
    if seed.unsigned_abs() > 9_007_199_254_740_991 {
        return Err(invalid("The province seed must be a safe integer"));
    }
    if kind.len() != total || elevation.len() != total || moisture.len() != total {
        return Err(invalid("Province fields must match the map dimensions"));
    }
    if ![input.land_province_pixels, input.sea_province_pixels].iter().all(|v| v.is_finite() && *v >= 20.0) {
        return Err(invalid("Province target areas must be finite and at least 20 pixels"));
    }
    for p in 0..total {
        if kind[p] > 2 || !elevation[p].is_finite() || !moisture[p].is_finite() {
            return Err(invalid("Province fields contain an unsupported kind or non-finite terrain value"));
        }
    }
    Ok(())
}

fn geometry<'a>(input: &WorldProvinceInput<'a>) -> ProvinceGeometryInput<'a> {
    ProvinceGeometryInput { width: input.width, height: input.height, kind: input.kind, group: None, line: None, wall_side: None }
}

/// Deterministic province geometry with periodic adjacency, but separate province IDs at the seam.
/// Native province bounding boxes use bitmap coordinates, not circular spans. Work is proportional to pixels
/// with bounded local candidate searches; no retained per-pixel objects or global site scans.
pub fn generate_world_provinces(input: &WorldProvinceInput) -> Result<WorldProvinces, MapError> {
    validate(input)?;
    let shape = geometry(input);
    assert_province_mask_feasible(&shape)?;
    let extent = Extent { width: input.width, height: input.height };
    assemble(&shape, &nearest_partition(input, extent)?, extent)
}

/// Land provinces for a window cut from a larger map (Rust-only, for `add_landmass`).
///
/// It runs exactly the `generate_world_provinces` pipeline on the window, with two differences:
/// - the window-relative limits (the sampling cell cap `min(width, height) / 20` and the native province
///   bounding box `/ 8`) come from `extent`, the full map, so a small window gets the province sizes and
///   bounding boxes the full map would give it;
/// - only the land (kind 1) provinces are returned, renumbered in their original order (which is the order of
///   their first pixel). Non-land pixels have `pixel == -1`, and `neighbors` keeps only land neighbours.
///
/// With `extent` equal to the window, the result is exactly the land provinces of `generate_world_provinces`
/// on the window. Sea and lake pixels are still partitioned (at `sea_province_pixels`) and then discarded:
/// four-province corner repairs see them, so the land result depends on them, and the window's sea and lake
/// fragments must satisfy the same rules. The partition wraps horizontally, so land on the window's first or
/// last column is refused rather than joined across a seam the real map does not have.
pub fn generate_land_provinces(input: &WorldProvinceInput, extent: ProvinceExtent) -> Result<WorldProvinces, MapError> {
    validate(input)?;
    if extent.width < input.width || extent.height < input.height {
        return Err(invalid("The province extent must contain the province window"));
    }
    if extent.width.checked_mul(extent.height).is_none_or(|total| total > MAP_PIXEL_LIMIT) {
        return Err(invalid("Province dimensions exceed the 13,238,272-pixel map limit"));
    }
    let WorldProvinceInput { width, height, kind, .. } = *input;
    if (0..height).any(|y| kind[y * width] == 1 || kind[y * width + width - 1] == 1) {
        return Err(invalid("Land must not touch the first or last column of a province window, where the partition wraps"));
    }
    let shape = geometry(input);
    assert_province_mask_feasible(&shape)?;
    let extent = Extent { width: extent.width, height: extent.height };
    let all = assemble(&shape, &nearest_partition(input, extent)?, extent)?;
    Ok(land_only(&all))
}

/// Keep the land provinces, renumbered in order, and their land neighbours.
fn land_only(all: &WorldProvinces) -> WorldProvinces {
    let mut map = vec![-1i32; all.kind.len()];
    let mut result = WorldProvinces {
        pixel: Vec::with_capacity(all.pixel.len()),
        kind: Vec::new(),
        size: Vec::new(),
        sum_x: Vec::new(),
        sum_y: Vec::new(),
        neighbors: Vec::new(),
    };
    for (id, &province_kind) in all.kind.iter().enumerate() {
        if province_kind != 1 {
            continue;
        }
        map[id] = result.kind.len() as i32;
        result.kind.push(1);
        result.size.push(all.size[id]);
        result.sum_x.push(all.sum_x[id]);
        result.sum_y.push(all.sum_y[id]);
    }
    for (id, &mapped) in map.iter().enumerate() {
        if mapped >= 0 {
            result.neighbors.push(all.neighbors[id].iter().filter(|&&other| map[other] >= 0).map(|&other| map[other] as usize).collect());
        }
    }
    result.pixel.extend(all.pixel.iter().map(|&id| map[id as usize]));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Field {
        width: usize,
        height: usize,
        kind: Vec<u8>,
        elevation: Vec<f32>,
        moisture: Vec<f32>,
    }

    /// An island with a lake and a smaller islet, all clear of the first and last columns.
    fn island(width: usize, height: usize) -> Field {
        let mut kind = vec![0u8; width * height];
        let mut elevation = vec![0f32; width * height];
        let mut moisture = vec![0f32; width * height];
        let (cx, cy) = (width as f64 * 0.45, height as f64 * 0.5);
        for y in 0..height {
            for x in 0..width {
                let p = y * width + x;
                let dx = (x as f64 - cx) / (width as f64 * 0.3);
                let dy = (y as f64 - cy) / (height as f64 * 0.35);
                let r = dx * dx + dy * dy;
                let (ix, iy) = (x as f64 - width as f64 * 0.85, y as f64 - height as f64 * 0.2);
                let islet = (ix * ix + iy * iy).sqrt() < 4.0;
                if r < 1.0 || islet {
                    kind[p] = 1;
                }
                let (lx, ly) = (x as f64 - cx, y as f64 - cy);
                if (lx * lx + ly * ly).sqrt() < 3.5 {
                    kind[p] = 2;
                }
                elevation[p] = ((1.0 - r).max(0.0) * 0.8) as f32;
                moisture[p] = (((x * 7 + y * 13) % 17) as f64 / 17.0 - 0.3) as f32;
            }
        }
        Field { width, height, kind, elevation, moisture }
    }

    fn input(field: &Field, seed: i64, land: f64, sea: f64) -> WorldProvinceInput<'_> {
        WorldProvinceInput {
            width: field.width,
            height: field.height,
            seed,
            kind: &field.kind,
            elevation: &field.elevation,
            moisture: &field.moisture,
            land_province_pixels: land,
            sea_province_pixels: sea,
        }
    }

    /// Every province holds one kind, is four-connected without the seam, keeps the bounding box limit, and no
    /// 2x2 corner (seam included) shows four provinces.
    fn assert_engine_rules(kind: &[u8], provinces: &WorldProvinces, width: usize, height: usize, extent: (usize, usize)) {
        let total = width * height;
        let count = provinces.kind.len();
        let mut seen = vec![false; count];
        let mut box_ = vec![(usize::MAX, 0usize, usize::MAX, 0usize); count];
        for p in 0..total {
            let id = provinces.pixel[p];
            if id < 0 {
                continue;
            }
            let id = id as usize;
            assert_eq!(provinces.kind[id], kind[p]);
            let (x, y) = (p % width, p / width);
            let b = &mut box_[id];
            *b = (b.0.min(x), b.1.max(x), b.2.min(y), b.3.max(y));
        }
        for (id, b) in box_.iter().enumerate() {
            assert!(b.1 - b.0 < (extent.0 / 8).max(1) + 1 && b.3 - b.2 < (extent.1 / 8).max(1) + 1, "province {id} box {b:?}");
        }
        for p in 0..total {
            let id = provinces.pixel[p];
            if id < 0 || seen[id as usize] {
                continue;
            }
            seen[id as usize] = true;
            let mut stack = vec![p];
            let mut visited = vec![false; total];
            visited[p] = true;
            let mut reached = 0;
            while let Some(c) = stack.pop() {
                reached += 1;
                let x = c % width;
                for q in [if x > 0 { Some(c - 1) } else { None }, if x + 1 < width { Some(c + 1) } else { None }, c.checked_sub(width), Some(c + width)]
                    .into_iter()
                    .flatten()
                {
                    if q < total && !visited[q] && provinces.pixel[q] == id {
                        visited[q] = true;
                        stack.push(q);
                    }
                }
            }
            assert_eq!(reached, provinces.size[id as usize], "province {id} is not connected");
        }
        for y in 0..height - 1 {
            for x in 0..width {
                let a = y * width + x;
                let b = y * width + (x + 1) % width;
                let ids = [a, b, a + width, b + width].map(|q| provinces.pixel[q]);
                if ids.contains(&-1) {
                    continue;
                }
                let distinct = (0..4).all(|i| (i + 1..4).all(|j| ids[i] != ids[j]));
                assert!(!distinct, "four-province corner at {x},{y}");
            }
        }
        assert_eq!(provinces.size.iter().sum::<usize>(), provinces.pixel.iter().filter(|&&id| id >= 0).count());
    }

    #[test]
    fn js_round_rounds_half_up() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(1.49), 1.0);
    }

    #[test]
    fn hash_matches_javascript() {
        // Values from the TS `hash` under Node.
        assert_eq!(hash(0, 0), 0.0);
        assert_eq!(hash(1, 2), 0.8738833826500922);
        assert_eq!(hash(12345, 678), 0.7066088677383959);
        assert_eq!(hash(-7, 123456), 0.5800115733873099);
    }

    #[test]
    fn circular_delta_wraps_to_the_nearest_copy() {
        assert_eq!(circular_delta(1.0, 99.0, 100.0), 2.0);
        assert_eq!(circular_delta(99.0, 1.0, 100.0), -2.0);
        assert_eq!(circular_delta(60.0, 10.0, 100.0), -50.0);
        // `Math.round(-0.5)` is -0, so the half way case keeps -50 on both sides.
        assert_eq!(circular_delta(10.0, 60.0, 100.0), -50.0);
    }

    #[test]
    fn repair_stages_order_strictest_first() {
        let line = [0u8; 4];
        let group = [0u16; 4];
        let stage = |same_group, avoid_line, avoid_wall| RepairStage { same_group, avoid_line, avoid_wall };
        let plain = ProvinceGeometryInput { width: 2, height: 2, kind: &[0; 4], ..Default::default() };
        assert_eq!(repair_stages(&plain), vec![stage(false, false, false)]);
        let full = ProvinceGeometryInput { group: Some(&group), line: Some(&line), wall_side: Some(&line), ..plain };
        assert_eq!(
            repair_stages(&full),
            vec![stage(true, true, true), stage(false, true, true), stage(true, false, true), stage(false, false, true), stage(false, false, false)]
        );
    }

    #[test]
    fn feasibility_counts_isolated_pixels_with_the_seam() {
        let checker: Vec<u8> = (0..400 * 400).map(|p| ((p % 400 + p / 400) % 2) as u8).collect();
        let error = assert_province_mask_feasible(&ProvinceGeometryInput { width: 400, height: 400, kind: &checker, ..Default::default() }).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_TOO_MANY_PROVINCES");
        assert_eq!(error.details, json!({ "isolated": 160_000 }));
        let field = island(96, 64);
        assert!(assert_province_mask_feasible(&geometry(&input(&field, 1, 120.0, 400.0))).is_ok());
    }

    #[test]
    fn removable_keeps_the_donor_connected() {
        // A 6x6 single part; removing a pixel in a straight 1-wide neck would cut it.
        let mut parts = Parts {
            pixel: vec![0; 36],
            parent: vec![0, 1],
            size: vec![36, 0],
            kind: vec![1, 1],
            origin: vec![0, 0],
            min_x: vec![0, 0],
            max_x: vec![5, 0],
            min_y: vec![0, 0],
            max_y: vec![5, 0],
            group: Vec::new(),
        };
        assert!(removable(&mut parts, 2 * 6 + 2, 6, 6));
        // Column 2 of rows 0..6 belongs to part 1 except pixel (2, 3): its left and right neighbours only meet through it.
        for y in 0..6 {
            if y != 3 {
                parts.pixel[y * 6 + 2] = 1;
            }
        }
        assert!(!removable(&mut parts, 3 * 6 + 2, 6, 6));
    }

    #[test]
    fn world_provinces_keep_the_engine_rules() {
        let field = island(96, 64);
        let provinces = generate_world_provinces(&input(&field, 42, 60.0, 300.0)).unwrap();
        assert_engine_rules(&field.kind, &provinces, 96, 64, (96, 64));
        assert!(provinces.kind.iter().filter(|&&k| k == 1).count() > 10);
        assert!(provinces.kind.contains(&2));
        // Deterministic.
        assert_eq!(provinces, generate_world_provinces(&input(&field, 42, 60.0, 300.0)).unwrap());
        assert_ne!(provinces.pixel, generate_world_provinces(&input(&field, 43, 60.0, 300.0)).unwrap().pixel);
    }

    #[test]
    fn world_provinces_match_the_typescript_partition() {
        // Province count, neighbour links and pixel digest of the TS `generateWorldProvinces` on the same field (Node 24, tsx).
        let field = island(96, 64);
        let provinces = generate_world_provinces(&input(&field, 42, 60.0, 300.0)).unwrap();
        let digest = provinces.pixel.iter().enumerate().fold(0u64, |acc, (p, &id)| acc.wrapping_mul(1_000_003).wrapping_add(id as u64 ^ p as u64));
        let neighbours: usize = provinces.neighbors.iter().map(Vec::len).sum();
        assert_eq!((provinces.kind.len(), neighbours, digest), (TS_COUNT, TS_NEIGHBOURS, TS_DIGEST));
    }

    const TS_COUNT: usize = 125;
    const TS_NEIGHBOURS: usize = 710;
    const TS_DIGEST: u64 = 11_374_819_664_062_721_631;

    #[test]
    fn input_checks_keep_the_typescript_messages() {
        let field = island(96, 64);
        let short = generate_world_provinces(&WorldProvinceInput { width: 15, ..input(&field, 1, 60.0, 300.0) }).unwrap_err();
        assert_eq!(
            (short.code.as_str(), short.message.as_str()),
            ("MAP_WORLD_INVALID_PROVINCES", "Province dimensions must be integers of at least 16 pixels")
        );
        let seed = generate_world_provinces(&input(&field, 1 << 53, 60.0, 300.0)).unwrap_err();
        assert_eq!(seed.message, "The province seed must be a safe integer");
        let target = generate_world_provinces(&input(&field, 1, 19.0, 300.0)).unwrap_err();
        assert_eq!(target.message, "Province target areas must be finite and at least 20 pixels");
        let nan = generate_world_provinces(&input(&field, 1, 60.0, f64::NAN)).unwrap_err();
        assert_eq!(nan.message, target.message);
        let mut bad = island(96, 64);
        bad.elevation[5] = f32::INFINITY;
        let terrain = generate_world_provinces(&input(&bad, 1, 60.0, 300.0)).unwrap_err();
        assert_eq!(terrain.message, "Province fields contain an unsupported kind or non-finite terrain value");
        let sized = generate_world_provinces(&WorldProvinceInput { height: 63, ..input(&field, 1, 60.0, 300.0) }).unwrap_err();
        assert_eq!(sized.message, "Province fields must match the map dimensions");
    }

    #[test]
    fn assemble_respects_groups_lines_and_walls() {
        let field = island(96, 64);
        let labels = nearest_partition(&input(&field, 7, 60.0, 300.0), Extent { width: 96, height: 64 }).unwrap();
        let group: Vec<u16> = (0..96 * 64).map(|p| u16::from(p % 96 >= 48)).collect();
        let line: Vec<u8> = (0..96 * 64).map(|p| u8::from(p / 96 == 30)).collect();
        let wall: Vec<u8> = (0..96 * 64).map(|p| if p % 96 < 40 { 1 } else { 2 }).collect();
        let shape = ProvinceGeometryInput { width: 96, height: 64, kind: &field.kind, group: Some(&group), line: Some(&line), wall_side: Some(&wall) };
        let provinces = assemble_world_provinces(&shape, &labels).unwrap();
        assert_engine_rules(&field.kind, &provinces, 96, 64, (96, 64));
        let error = assemble_world_provinces(&shape, &labels[1..]).unwrap_err();
        assert_eq!(error.message, "Province fields must match the map dimensions");
    }

    #[test]
    fn land_provinces_are_the_land_of_the_world_partition() {
        let field = island(96, 64);
        let world = generate_world_provinces(&input(&field, 42, 60.0, 300.0)).unwrap();
        let land = generate_land_provinces(&input(&field, 42, 60.0, 300.0), ProvinceExtent { width: 96, height: 64 }).unwrap();
        assert_eq!(land, land_only(&world));
        assert!(land.kind.iter().all(|&k| k == 1));
        for p in 0..96 * 64 {
            assert_eq!(land.pixel[p] >= 0, field.kind[p] == 1);
        }
        let land_count = world.kind.iter().filter(|&&k| k == 1).count();
        assert_eq!(land.kind.len(), land_count);
    }

    #[test]
    fn land_provinces_take_the_limits_from_the_full_map() {
        let field = island(96, 64);
        // Inside a 96x64 window the cell cap is 3 pixels; a 1920x1280 map lifts it to the requested area.
        let window = generate_land_provinces(&input(&field, 42, 120.0, 300.0), ProvinceExtent { width: 96, height: 64 }).unwrap();
        let wide = generate_land_provinces(&input(&field, 42, 120.0, 300.0), ProvinceExtent { width: 1920, height: 1280 }).unwrap();
        assert_engine_rules(&field.kind, &wide, 96, 64, (1920, 1280));
        assert!(wide.kind.len() < window.kind.len(), "{} vs {}", wide.kind.len(), window.kind.len());
    }

    #[test]
    fn land_provinces_refuse_an_edge_column_and_a_small_extent() {
        let mut field = island(96, 64);
        field.kind[10 * 96 + 95] = 1;
        let error = generate_land_provinces(&input(&field, 1, 60.0, 300.0), ProvinceExtent { width: 96, height: 64 }).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_INVALID_PROVINCES");
        let field = island(96, 64);
        let error = generate_land_provinces(&input(&field, 1, 60.0, 300.0), ProvinceExtent { width: 95, height: 64 }).unwrap_err();
        assert_eq!(error.message, "The province extent must contain the province window");
    }
}
