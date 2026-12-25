//! Straits, canals, passes and impassable ranges of a world built from a geography model
//! (ADR 0062), ported from `src/hoi4_agent_tools/map/gameplay/crossings.ts`. A model strait
//! becomes a named `sea` crossing in `adjacencies.csv` with its rule in `adjacency_rules.txt`; an
//! impassable range becomes `impassable` rows except at its declared passes; passes with a fort
//! level place land forts on the provinces that hold the gate.
//!
//! The planner reads only the province raster, its graph and the resolved model.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::facts::{
    BorderStat, BorderTable, CenterSource, LAKE, LAND, ProvinceFeatures, ProvinceRasterView, SEA, center_of, closest_approach, collect_contacts,
    distance_on_map, pair_key, pair_of,
};
use super::geo::{GameplayGeography, ResolvedStrait, ResolvedStraitEnd, StraitRule, strait_rule_name};
use crate::model::MapError;
use crate::relief::geography::{
    GeoPoint, RangeBarrier, RangeProfile, ResolvedPass, ResolvedRange, RowStrip, clear_band_strip, create_band_strip, rasterize_band_strip, row_strips,
    sample_along,
};
use crate::relief::math::js_round;

/// Hard cap on `impassable` rows (the base game has 93).
pub const IMPASSABLE_ROW_LIMIT: usize = 2_000;
/// Largest gap of an automatically detected strait, in pixels (the base game's largest is 30).
pub const DEFAULT_AUTO_STRAIT_GAP_PX: f64 = 24.0;
/// A model strait whose shores are farther apart than this (or 1.5 times its width) is reported.
pub const STRAIT_NARROW_LIMIT_PX: f64 = 48.0;
/// Most automatically detected straits one world may add.
pub const AUTO_STRAIT_LIMIT: usize = 400;
/// Border pixel pairs inside a pass window that free a pair: any border through the gate is the gate.
const GATE_HITS: u32 = 1;

/// `CrossingNote`.
#[derive(Debug, Clone, PartialEq)]
pub struct CrossingNote {
    pub code: &'static str,
    /// `warning` or `info`.
    pub severity: &'static str,
    pub message: String,
    pub details: Option<Value>,
}

fn note(code: &'static str, severity: &'static str, message: String, details: Value) -> CrossingNote {
    CrossingNote { code, severity, message, details: Some(details) }
}

/// The crossing line in pixels, y counted from the bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrossingLine {
    pub start_x: usize,
    pub start_y: usize,
    pub stop_x: usize,
    pub stop_y: usize,
}

/// `AdjacencyRow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjacencyRow {
    /// Province ids (1-based).
    pub from: usize,
    pub to: usize,
    /// `sea` or `impassable`.
    pub kind: &'static str,
    pub through: i64,
    /// Absent writes -1.
    pub line: Option<CrossingLine>,
    pub rule: String,
    pub comment: String,
}

/// `AdjacencyRule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjacencyRule {
    pub name: String,
    pub comment: String,
    pub access: StraitRule,
    pub required: Vec<usize>,
    pub icon: usize,
}

/// `FortSite`.
#[derive(Debug, Clone, PartialEq)]
pub struct FortSite {
    /// Province index (0-based) and land fort level.
    pub province: usize,
    pub level: f64,
    pub pass: String,
}

/// `PassReport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassReport {
    pub id: String,
    pub range: String,
    /// Province indices that form the open crossing(s) of the gate.
    pub open: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CrossingSummary {
    pub straits: usize,
    pub auto_straits: usize,
    pub canals: usize,
    pub impassable_rows: usize,
    pub ranges: usize,
    pub passes: usize,
}

/// `CrossingPlan`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CrossingPlan {
    pub rows: Vec<AdjacencyRow>,
    pub rules: Vec<AdjacencyRule>,
    pub notes: Vec<CrossingNote>,
    pub forts: Vec<FortSite>,
    pub passes: Vec<PassReport>,
    /// Pairs (province indices) blocked by an impassable range.
    pub blocked: Vec<(usize, usize)>,
    /// Unordered province pairs freed at a pass (they carry no row).
    pub gates: Vec<(usize, usize)>,
    pub summary: CrossingSummary,
}

/// `CrossingInput`.
pub struct CrossingInput<'a> {
    pub width: usize,
    pub height: usize,
    pub geography: &'a GameplayGeography,
    pub view: &'a ProvinceRasterView,
    /// Province kind by index: 0 sea, 1 land, 2 lake.
    pub kind: &'a [u8],
    pub neighbors: &'a [Vec<usize>],
    pub center: &'a dyn CenterSource,
    pub features: &'a ProvinceFeatures,
    pub borders: &'a BorderTable,
    /// Add a crossing for every pair of landmasses a single sea province separates narrowly.
    pub auto_straits_max_gap_px: Option<f64>,
    /// Indices (into `geography.lakes`) of the lakes written as inland seas.
    pub inland_seas: &'a [usize],
    /// Most `impassable` rows allowed; default [`IMPASSABLE_ROW_LIMIT`].
    pub impassable_limit: Option<usize>,
    pub signal: Option<&'a AtomicBool>,
}

impl CrossingInput<'_> {
    fn touches(&self, a: usize, b: usize) -> bool {
        self.neighbors[a].contains(&b)
    }

    fn sorted_neighbors(&self, id: usize) -> Vec<usize> {
        let mut list = self.neighbors[id].clone();
        list.sort_unstable();
        list
    }
}

fn rule_name_for(id: &str, used: &mut HashSet<String>) -> String {
    let mut base = String::new();
    for c in id.to_uppercase().chars() {
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            base.push(c);
        } else if !base.ends_with('_') {
            base.push('_');
        }
    }
    let trimmed = base.trim_matches('_');
    let base = if trimmed.is_empty() { "CROSSING" } else { trimmed };
    let mut name = base.to_string();
    let mut suffix = 2;
    while used.contains(&name) {
        name = format!("{base}_{suffix}");
        suffix += 1;
    }
    used.insert(name.clone());
    name
}

fn comment_of(name: Option<&str>, id: &str) -> String {
    let parts: Vec<&str> = name.unwrap_or(id).split([';', '\r', '\n']).collect();
    // A run of separators is one space.
    let last = parts.len() - 1;
    let kept: Vec<&str> = parts.iter().enumerate().filter(|&(at, part)| !part.is_empty() || at == 0 || at == last).map(|(_, part)| *part).collect();
    kept.join(" ").trim().to_string()
}

// ---------------------------------------------------------------------------------------------
// Geometry helpers

/// Pixels (as indices) along a polyline of frame points, in order, without immediate repeats.
fn pixels_along(points: &[GeoPoint], width: usize, height: usize) -> Vec<usize> {
    let px = |value: f64, size: usize| f64::max(0.0, f64::min(size as f64 - 1.0, (value * size as f64).floor()));
    let mut out: Vec<usize> = Vec::new();
    for pair in points.windows(2) {
        let (ax, ay) = (px(pair[0].x, width), px(pair[0].y, height));
        let (bx, by) = (px(pair[1].x, width), px(pair[1].y, height));
        let steps = f64::max((bx - ax).abs(), f64::max((by - ay).abs(), 1.0));
        for step in 0..=steps as u64 {
            let x = (ax + ((bx - ax) * step as f64) / steps + 0.5).floor() as usize;
            let y = (ay + ((by - ay) * step as f64) / steps + 0.5).floor() as usize;
            let pixel = y * width + x;
            if out.last() != Some(&pixel) {
                out.push(pixel);
            }
        }
    }
    if let [only] = points {
        out.push(px(only.y, height) as usize * width + px(only.x, width) as usize);
    }
    out
}

/// The nearest pair of ring vertices between two lands, as frame points.
fn nearest_vertices(geography: &GameplayGeography, first: &str, second: &str) -> Option<(GeoPoint, GeoPoint)> {
    let a = geography.get_land(first)?;
    let b = geography.get_land(second)?;
    let aspect = geography.frame.height as f64 / geography.frame.width as f64;
    let mut best = f64::INFINITY;
    let mut pair = None;
    for ring_a in &a.area.outers {
        for i in 0..ring_a.xs.len() {
            for ring_b in &b.area.outers {
                for j in 0..ring_b.xs.len() {
                    let dx = ring_a.xs[i] - ring_b.xs[j];
                    let dy = (ring_a.ys[i] - ring_b.ys[j]) * aspect;
                    let d = dx * dx + dy * dy;
                    if d < best {
                        best = d;
                        pair = Some((GeoPoint { x: ring_a.xs[i], y: ring_a.ys[i] }, GeoPoint { x: ring_b.xs[j], y: ring_b.ys[j] }));
                    }
                }
            }
        }
    }
    pair
}

fn nearest_vertex_to(geography: &GameplayGeography, land_id: &str, x: f64, y: f64) -> Option<GeoPoint> {
    let land = geography.get_land(land_id)?;
    let aspect = geography.frame.height as f64 / geography.frame.width as f64;
    let mut best = f64::INFINITY;
    let mut found = None;
    for ring in &land.area.outers {
        for i in 0..ring.xs.len() {
            let dx = ring.xs[i] - x;
            let dy = (ring.ys[i] - y) * aspect;
            let d = dx * dx + dy * dy;
            if d < best {
                best = d;
                found = Some(GeoPoint { x: ring.xs[i], y: ring.ys[i] });
            }
        }
    }
    found
}

/// The probe line a strait is resolved along, in frame coordinates.
fn strait_probe(geography: &GameplayGeography, strait: &ResolvedStrait, width: f64, height: f64) -> Vec<GeoPoint> {
    if let Some(path) = strait.path.as_ref().filter(|path| path.len() >= 2) {
        return path.clone();
    }
    let [first, second] = &strait.between;
    let ends = if let (ResolvedStraitEnd::Land { id: a }, ResolvedStraitEnd::Land { id: b }) = (first, second) {
        nearest_vertices(geography, a, b)
    } else {
        let point_of = |end: &ResolvedStraitEnd, other: &ResolvedStraitEnd| match (end, other) {
            (ResolvedStraitEnd::Point { x, y, .. }, _) => Some(GeoPoint { x: *x, y: *y }),
            (ResolvedStraitEnd::Land { id }, ResolvedStraitEnd::Point { x, y, .. }) => nearest_vertex_to(geography, id, *x, *y),
            _ => None,
        };
        point_of(first, second).zip(point_of(second, first))
    };
    let Some((a, b)) = ends else { return Vec::new() };
    // The ends lie on coasts; run the line a little way inland so it starts and ends on land.
    let dx = (b.x - a.x) * width;
    let dy = (b.y - a.y) * height;
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1.0 {
        return vec![a, b];
    }
    let reach = 14.0;
    vec![
        GeoPoint { x: a.x - ((dx / length) * reach) / width, y: a.y - ((dy / length) * reach) / height },
        GeoPoint { x: b.x + ((dx / length) * reach) / width, y: b.y + ((dy / length) * reach) / height },
    ]
}

// ---------------------------------------------------------------------------------------------
// Sea crossings

#[derive(Debug, Clone)]
struct Triple {
    /// The provinces of the channel between the shores; `through` is one of them.
    via: Vec<usize>,
    from: usize,
    through: usize,
    to: usize,
}

impl Triple {
    fn single(from: usize, through: usize, to: usize) -> Self {
        Self { via: vec![through], from, through, to }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrossingKind {
    LandToLand,
    SeaToSea,
}

struct StraitCandidate {
    id: String,
    name: Option<String>,
    rule: Option<StraitRule>,
    declared_width: Option<f64>,
    triple: Triple,
    crossing: CrossingKind,
    auto: bool,
}

fn pair_of_ends(triple: &Triple) -> (usize, usize) {
    (triple.from.min(triple.to), triple.from.max(triple.to))
}

/// Find (from, through, to) along a sequence of provinces: the two ends are of one kind, the
/// middle one of the other kind and touching both ends. Land to land is preferred.
fn triple_along(
    sequence: &[usize],
    pixels_in: &HashMap<usize, u64>,
    input: &CrossingInput<'_>,
    expected: [Option<usize>; 2],
) -> Option<(Triple, CrossingKind)> {
    // Maximal runs of provinces of one kind along the line; a lake ends a run.
    let mut runs: Vec<(u8, Vec<usize>)> = Vec::new();
    for &province in sequence {
        let kind = input.kind[province];
        match runs.last_mut() {
            Some(last) if last.0 == kind => last.1.push(province),
            _ => runs.push((kind, vec![province])),
        }
    }
    let land_is = |province: usize, land: Option<usize>| land.is_some_and(|land| usize::try_from(input.features.land[province]) == Ok(land));
    let mut best: Option<(Triple, CrossingKind, f64)> = None;
    for window in runs.windows(3) {
        let (before, middle, after) = (&window[0], &window[1], &window[2]);
        if middle.0 == LAKE || before.0 != after.0 || before.0 == middle.0 || before.0 == LAKE {
            continue;
        }
        let (Some(&from), Some(&to)) = (before.1.last(), after.1.first()) else { continue };
        if from == to || input.touches(from, to) {
            continue;
        }
        // The through province touches both shores when it can; narrow channels cut in two reach
        // only one, as six of the base game's 151 crossings do.
        let mut through = middle.1[0];
        let mut through_score = f64::NEG_INFINITY;
        for &member in &middle.1 {
            let touching = u64::from(input.touches(member, from)) + u64::from(input.touches(member, to));
            let score = (touching * 1_000_000 + pixels_in.get(&member).copied().unwrap_or(0)) as f64;
            if score > through_score {
                through_score = score;
                through = member;
            }
        }
        if !input.touches(through, from) && !input.touches(through, to) {
            continue;
        }
        let mut score = through_score / 1_000_000.0;
        if before.0 == LAND {
            score += 100.0;
        }
        if land_is(from, expected[0]) {
            score += 10.0;
        }
        if land_is(to, expected[1]) {
            score += 10.0;
        }
        if best.as_ref().is_none_or(|best| score > best.2) {
            let crossing = if before.0 == LAND { CrossingKind::LandToLand } else { CrossingKind::SeaToSea };
            best = Some((Triple { from, through, to, via: middle.1.clone() }, crossing, score));
        }
    }
    best.map(|(triple, crossing, _)| (triple, crossing))
}

fn land_index_of(geography: &GameplayGeography, end: &ResolvedStraitEnd) -> Option<usize> {
    let id = match end {
        ResolvedStraitEnd::Land { id } => id.as_str(),
        ResolvedStraitEnd::Point { land_id, .. } => land_id.as_deref()?,
    };
    geography.lands.iter().position(|land| land.id == id)
}

/// When the line crosses no clean land-sea-land triple, look for a sea province that touches land
/// provinces of both declared lands near the strait's middle.
fn triple_by_search(strait: &ResolvedStrait, probe: &[GeoPoint], input: &CrossingInput<'_>, expected: [Option<usize>; 2]) -> Option<Triple> {
    let [Some(first), Some(second)] = expected else { return None };
    let width = input.width as f64;
    let (start, end) = (probe.first()?, probe.last()?);
    let mid_x = ((start.x + end.x) / 2.0) * width;
    let mid_y = ((start.y + end.y) / 2.0) * input.height as f64;
    if first == second {
        return same_land_triple(*start, *end, input, first, (mid_x, mid_y), strait.width * width);
    }
    let reach = f64::max(0.12 * width, strait.width * width * 4.0);
    let mut best: Option<(Triple, f64)> = None;
    for through in 0..input.kind.len() {
        if input.kind[through] != SEA {
            continue;
        }
        let (cx, cy) = center_of(input.center, through);
        let d = distance_on_map(cx, cy, mid_x, mid_y, width);
        if d > reach {
            continue;
        }
        let (mut from, mut to) = (None, None);
        for other in input.sorted_neighbors(through) {
            if input.kind[other] != LAND {
                continue;
            }
            let land = usize::try_from(input.features.land[other]).ok();
            if land == Some(first) && from.is_none() {
                from = Some(other);
            } else if land == Some(second) && to.is_none() {
                to = Some(other);
            }
        }
        let (Some(from), Some(to)) = (from, to) else { continue };
        if input.touches(from, to) {
            continue;
        }
        if best.as_ref().is_none_or(|best| d < best.1) {
            best = Some((Triple::single(from, through, to), d));
        }
    }
    best.map(|(triple, _)| triple)
}

/// A crossing between two coasts of one land: the sea province nearest the strait's middle whose
/// land neighbours on that land include one near each end that do not touch each other.
fn same_land_triple(start: GeoPoint, end: GeoPoint, input: &CrossingInput<'_>, land: usize, (mid_x, mid_y): (f64, f64), strait_width: f64) -> Option<Triple> {
    let width = input.width as f64;
    let height = input.height as f64;
    let reach = f64::max(0.12 * width, strait_width * 4.0);
    let mut best: Option<(Triple, f64)> = None;
    for through in 0..input.kind.len() {
        if input.kind[through] != SEA {
            continue;
        }
        let (cx, cy) = center_of(input.center, through);
        let d = distance_on_map(cx, cy, mid_x, mid_y, width);
        if d > reach {
            continue;
        }
        let shores: Vec<usize> = input
            .sorted_neighbors(through)
            .into_iter()
            .filter(|&other| input.kind[other] == LAND && usize::try_from(input.features.land[other]) == Ok(land))
            .collect();
        let nearest = |point: GeoPoint| {
            let mut chosen = None;
            let mut distance = f64::INFINITY;
            for &shore in &shores {
                let (x, y) = center_of(input.center, shore);
                let next = distance_on_map(x, y, point.x * width, point.y * height, width);
                if next < distance {
                    chosen = Some(shore);
                    distance = next;
                }
            }
            chosen
        };
        let (Some(from), Some(to)) = (nearest(start), nearest(end)) else { continue };
        if from == to || input.touches(from, to) {
            continue;
        }
        if best.as_ref().is_none_or(|best| d < best.1) {
            best = Some((Triple::single(from, through, to), d));
        }
    }
    best.map(|(triple, _)| triple)
}

fn plan_model_straits(input: &CrossingInput<'_>, notes: &mut Vec<CrossingNote>) -> Vec<StraitCandidate> {
    let mut out = Vec::new();
    for strait in &input.geography.straits {
        let probe = strait_probe(input.geography, strait, input.width as f64, input.height as f64);
        if probe.len() < 2 {
            notes.push(note(
                "MAP_STRAIT_UNRESOLVED",
                "warning",
                format!("Strait {} has no usable line between its ends; no crossing was written", strait.id),
                json!({ "straitId": strait.id }),
            ));
            continue;
        }
        let mut sequence: Vec<usize> = Vec::new();
        let mut pixels_in: HashMap<usize, u64> = HashMap::new();
        for pixel in pixels_along(&probe, input.width, input.height) {
            let province = input.view.pixel[pixel] as usize;
            *pixels_in.entry(province).or_insert(0) += 1;
            if sequence.last() != Some(&province) {
                sequence.push(province);
            }
        }
        let expected = [land_index_of(input.geography, &strait.between[0]), land_index_of(input.geography, &strait.between[1])];
        let found = triple_along(&sequence, &pixels_in, input, expected)
            .or_else(|| triple_by_search(strait, &probe, input, expected).map(|triple| (triple, CrossingKind::LandToLand)));
        let Some((triple, crossing)) = found else {
            notes.push(note(
                "MAP_STRAIT_UNRESOLVED",
                "warning",
                format!(
                    "Strait {} separates no two provinces through a single province between them; it needs a narrower channel or a path through one sea province",
                    strait.id
                ),
                json!({ "straitId": strait.id, "provincesAlongLine": sequence.len() }),
            ));
            continue;
        };
        out.push(StraitCandidate {
            id: strait.id.clone(),
            name: strait.name.clone(),
            rule: Some(strait.rule),
            declared_width: Some(strait.width),
            triple,
            crossing,
            auto: false,
        });
    }
    out
}

/// Land provinces grouped by the landmass they belong to (connected over land borders).
fn landmasses(input: &CrossingInput<'_>) -> Vec<Option<usize>> {
    let mut label = vec![None; input.kind.len()];
    let mut next = 0;
    for start in 0..input.kind.len() {
        if input.kind[start] != LAND || label[start].is_some() {
            continue;
        }
        let mut stack = vec![start];
        label[start] = Some(next);
        while let Some(current) = stack.pop() {
            for &other in &input.neighbors[current] {
                if input.kind[other] == LAND && label[other].is_none() {
                    label[other] = Some(next);
                    stack.push(other);
                }
            }
        }
        next += 1;
    }
    label
}

/// Narrow channels the model did not declare: two landmasses a single sea province separates.
fn plan_auto_straits(input: &CrossingInput<'_>, taken: &HashSet<(usize, usize)>, max_gap_px: f64, notes: &mut Vec<CrossingNote>) -> Vec<StraitCandidate> {
    let mass = landmasses(input);
    let mut pairs: Vec<Triple> = Vec::new();
    for through in 0..input.kind.len() {
        if input.kind[through] != SEA {
            continue;
        }
        let mut by_mass: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for other in input.sorted_neighbors(through) {
            if let Some(of) = mass[other] {
                by_mass.entry(of).or_default().push(other);
            }
        }
        let masses: Vec<&Vec<usize>> = by_mass.values().collect();
        for (i, first) in masses.iter().enumerate() {
            for second in &masses[i + 1..] {
                for &from in first.iter() {
                    for &to in second.iter() {
                        if !taken.contains(&(from.min(to), from.max(to))) {
                            pairs.push(Triple::single(from, through, to));
                        }
                    }
                }
            }
        }
    }
    let count = input.view.count;
    let wanted: HashSet<usize> = pairs.iter().flat_map(|p| [p.from * count + p.through, p.to * count + p.through]).collect();
    let contacts = collect_contacts(input.view, &wanted);
    let mut scored: Vec<(Triple, f64)> = Vec::new();
    for pair in pairs {
        let (Some(left), Some(right)) = (contacts.get(&(pair.from * count + pair.through)), contacts.get(&(pair.to * count + pair.through))) else {
            continue;
        };
        if let Some(approach) = closest_approach(left, right, input.width, 200)
            && approach.gap <= max_gap_px
        {
            scored.push((pair, approach.gap));
        }
    }
    scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| (a.0.from, a.0.to, a.0.through).cmp(&(b.0.from, b.0.to, b.0.through))));
    let mut chosen: Vec<StraitCandidate> = Vec::new();
    let mut used = HashSet::new();
    for (pair, _) in scored {
        let key = pair_of_ends(&pair);
        if used.contains(&key) {
            continue;
        }
        if chosen.len() >= AUTO_STRAIT_LIMIT {
            notes.push(note(
                "MAP_STRAIT_AUTO_LIMIT",
                "warning",
                format!("More than {AUTO_STRAIT_LIMIT} narrow channels were detected; only the {AUTO_STRAIT_LIMIT} narrowest were written"),
                json!({ "limit": AUTO_STRAIT_LIMIT, "maxGapPx": max_gap_px }),
            ));
            break;
        }
        used.insert(key);
        chosen.push(StraitCandidate {
            id: format!("auto_{}_{}", pair.from + 1, pair.to + 1),
            name: None,
            rule: None,
            declared_width: None,
            triple: pair,
            crossing: CrossingKind::LandToLand,
            auto: true,
        });
    }
    chosen
}

/// A canal for each sealed inland sea: a land province between it and the open sea.
fn plan_inland_sea_canals(input: &CrossingInput<'_>, connected: &HashSet<usize>, notes: &mut Vec<CrossingNote>) -> Vec<StraitCandidate> {
    let mut out = Vec::new();
    for &lake_index in input.inland_seas {
        let lake = &input.geography.lakes[lake_index];
        let in_lake = |id: usize| usize::try_from(input.features.lake[id]) == Ok(lake_index);
        let members: Vec<usize> = (0..input.kind.len()).filter(|&id| input.kind[id] == SEA && in_lake(id)).collect();
        if members.is_empty() {
            continue;
        }
        let mut body: BTreeSet<usize> = members.iter().copied().collect();
        // Extend over sea provinces joined to the members; a body that reaches outside is not sealed.
        let mut stack = members;
        let mut reaches_ocean = false;
        while let Some(current) = stack.pop() {
            for &other in &input.neighbors[current] {
                if input.kind[other] == SEA && !body.contains(&other) {
                    if in_lake(other) {
                        body.insert(other);
                        stack.push(other);
                    } else {
                        reaches_ocean = true;
                    }
                }
            }
        }
        if reaches_ocean {
            notes.push(note(
                "MAP_INLAND_SEA_OPEN",
                "info",
                format!("Inland sea {} touches the open sea; ships can sail between them and no canal was needed", lake.id),
                json!({ "lakeId": lake.id, "provinces": body.len() }),
            ));
            continue;
        }
        // A model strait that already joins the inland sea to another sea is the canal.
        if body.iter().any(|province| connected.contains(province)) {
            notes.push(note(
                "MAP_INLAND_SEA_CONNECTED",
                "info",
                format!("Inland sea {} is joined to the open sea by a declared strait", lake.id),
                json!({ "lakeId": lake.id }),
            ));
            continue;
        }
        // The nearest sea beyond one land province, else beyond two (the canal's through province
        // then touches the inland sea only, as the base game's narrow crossings sometimes do).
        let mut best: Option<(Triple, f64)> = None;
        let mut consider = |from: usize, to: usize, via: Vec<usize>, score: f64| {
            if best.as_ref().is_none_or(|best| score < best.1) {
                best = Some((Triple { from, through: via[0], to, via }, score));
            }
        };
        let distance = |a: usize, b: usize| {
            let (ax, ay) = center_of(input.center, a);
            let (bx, by) = center_of(input.center, b);
            distance_on_map(ax, ay, bx, by, input.width as f64)
        };
        for &sea in &body {
            for first in input.sorted_neighbors(sea) {
                if input.kind[first] != LAND {
                    continue;
                }
                for far in input.sorted_neighbors(first) {
                    if input.kind[far] == SEA && !body.contains(&far) {
                        consider(sea, far, vec![first], distance(sea, far));
                    } else if input.kind[far] == LAND && far != first {
                        for beyond in input.sorted_neighbors(far) {
                            if input.kind[beyond] != SEA || body.contains(&beyond) {
                                continue;
                            }
                            consider(sea, beyond, vec![first, far], 10_000.0 + distance(sea, beyond));
                        }
                    }
                }
            }
        }
        let Some((triple, _)) = best else {
            notes.push(note(
                "MAP_INLAND_SEA_SEALED",
                "warning",
                format!(
                    "Inland sea {} lies more than two land provinces from the open sea, so ships cannot leave it; declare a strait with a path from the lake across the land, or move the lake nearer the coast",
                    lake.id
                ),
                json!({ "lakeId": lake.id, "provinces": body.len() }),
            ));
            continue;
        };
        out.push(StraitCandidate {
            id: format!("{}_canal", lake.id),
            name: lake.name.as_ref().map(|name| format!("{name} canal")),
            rule: Some(StraitRule::Open),
            declared_width: None,
            triple,
            crossing: CrossingKind::SeaToSea,
            auto: false,
        });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Ranges and passes

#[derive(Default)]
struct PairHit {
    wall: u32,
    /// Hits by pass position.
    gate: BTreeMap<usize, u32>,
}

struct RangeScan<'a> {
    range: &'a ResolvedRange,
    /// `(pair key, hit)` in the order first seen.
    hits: Vec<(usize, PairHit)>,
    passes: Vec<&'a ResolvedPass>,
}

fn pass_half_window(pass: &ResolvedPass, width: f64) -> f64 {
    f64::max(6.0, pass.width * width * 0.75 + 4.0)
}

fn passes_of<'a>(geography: &'a GameplayGeography, range: &ResolvedRange) -> Vec<&'a ResolvedPass> {
    range.pass_ids.iter().filter_map(|id| geography.get_pass(id)).collect()
}

fn scan_range<'a>(range: &'a ResolvedRange, input: &CrossingInput<'a>) -> Result<RangeScan<'a>, MapError> {
    let (width, height) = (input.width, input.height);
    let grid = crate::relief::geography::RasterGrid { width, height };
    let w = width as f64;
    let passes = passes_of(input.geography, range);
    let mut half_width_px: f64 = 0.0;
    for &half in &range.path.half_width {
        half_width_px = half_width_px.max(half * w);
    }
    // A wall is straight and the partition cuts along it; a ridge crest may wander off the path.
    let band = if range.profile == RangeProfile::Wall { 6.0 } else { f64::max(6.0, f64::min(40.0, 0.4 * half_width_px)) };
    let mut index: HashMap<usize, usize> = HashMap::new();
    let mut hits: Vec<(usize, PairHit)> = Vec::new();
    let length_px = f64::max(1.0, range.path.length * w);
    let windows: Vec<f64> = passes.iter().map(|pass| pass_half_window(pass, w) / length_px).collect();
    let in_pass = |t: f64| {
        passes.iter().enumerate().position(|(position, pass)| {
            let mut delta = (t - pass.at).abs();
            if range.path.closed && delta > 0.5 {
                delta = 1.0 - delta;
            }
            delta <= windows[position]
        })
    };
    let x0 = f64::max(0.0, (range.path.bounds.x0 * w - band - 2.0).floor()) as i64;
    let x1 = f64::min(w - 2.0, (range.path.bounds.x1 * w + band + 2.0).ceil()) as i64;
    let y0 = f64::max(0.0, (range.path.bounds.y0 * height as f64 - band - 2.0).floor()) as i64;
    let y1 = f64::min(height as f64 - 1.0, (range.path.bounds.y1 * height as f64 + band + 2.0).ceil()) as i64;
    let rows = 64;
    let mut active = create_band_strip(grid, RowStrip { y0: 0, y1: rows + 1 });
    let last_row = usize::try_from(y1 + 1).unwrap_or(0);
    for strip in row_strips(crate::relief::geography::RasterGrid { width, height: last_row }, rows) {
        if (strip.y1 as i64) <= y0 {
            continue;
        }
        if input.signal.is_some_and(|signal| signal.load(Ordering::Relaxed)) {
            return Err(MapError::plain("MAP_OPERATION_ABORTED", "The map operation was aborted"));
        }
        let extended = RowStrip { y0: strip.y0, y1: usize::min(height, strip.y1 + 1) };
        active.strip = extended;
        clear_band_strip(&mut active);
        rasterize_band_strip(&range.path, grid, extended, band, &mut active);
        let first = i64::max(strip.y0 as i64, y0) as usize;
        for y in first..strip.y1 {
            if y as i64 > y1 {
                break;
            }
            for x in x0..=x1 {
                let x = x as usize;
                let cell = (y - extended.y0) * width + x;
                let p = y * width + x;
                if active.distance[cell] == f32::INFINITY {
                    continue;
                }
                let a = input.view.pixel[p] as usize;
                if input.kind[a] != LAND {
                    continue;
                }
                let mut probe = |q: usize, q_cell: usize| {
                    let b = input.view.pixel[q] as usize;
                    if a == b || input.kind[b] != LAND {
                        return;
                    }
                    let dp = active.distance[cell];
                    let dq = active.distance[q_cell];
                    if dq == f32::INFINITY || i32::from(active.side[cell]) * i32::from(active.side[q_cell]) > 0 {
                        return;
                    }
                    let t = f64::from(if dp <= dq { active.t[cell] } else { active.t[q_cell] });
                    let key = pair_key(a, b, input.view.count);
                    let at = *index.entry(key).or_insert_with(|| {
                        hits.push((key, PairHit::default()));
                        hits.len() - 1
                    });
                    let hit = &mut hits[at].1;
                    match in_pass(t) {
                        Some(pass) => *hit.gate.entry(pass).or_insert(0) += 1,
                        None => hit.wall += 1,
                    }
                };
                if x + 1 < width {
                    probe(p + 1, cell + 1);
                }
                if y + 1 < extended.y1 {
                    probe(p + width, cell + width);
                }
            }
        }
    }
    Ok(RangeScan { range, hits, passes })
}

/// A pair is a wall crossing when enough of its border lies across the range's line.
fn is_wall_pair(hit: &PairHit, stat: Option<&BorderStat>) -> bool {
    if hit.wall < 1 {
        return false;
    }
    let total = stat.map_or(f64::from(hit.wall), |stat| stat.count);
    f64::from(hit.wall) >= 0.2 * total
}

/// A line through a point with a tangent, in pixels.
#[derive(Clone, Copy)]
struct Line {
    cx: f64,
    cy: f64,
    tx: f64,
    ty: f64,
}

/// The province of the first pixel strictly on one side of a line, walking out along the normal in
/// half-pixel steps up to three pixels. `side` 1 is the right of travel as drawn on screen.
fn beside_line(input: &CrossingInput<'_>, line: Line, side: f64) -> Option<usize> {
    let Line { cx, cy, tx, ty } = line;
    for step in 1..=6 {
        let k = side * f64::from(step) * 0.5;
        let x = (cx - ty * k).floor();
        let y = (cy + tx * k).floor();
        if x < 0.0 || y < 0.0 || x >= input.width as f64 || y >= input.height as f64 {
            return None;
        }
        let cross = tx * (y + 0.5 - cy) - ty * (x + 0.5 - cx);
        if cross * side > 0.25 || step == 6 {
            return usize::try_from(input.view.pixel[y as usize * input.width + x as usize]).ok();
        }
    }
    None
}

/// True when province `own`, which lies on both sides of the line here, continues into land on
/// the given side.
fn reaches_on(input: &CrossingInput<'_>, line: Line, side: f64, own: usize) -> bool {
    let Line { cx, cy, tx, ty } = line;
    for step in 1..=6 {
        let x = (cx - ty * side * f64::from(step)).floor();
        let y = (cy + tx * side * f64::from(step)).floor();
        if x < 0.0 || y < 0.0 || x >= input.width as f64 || y >= input.height as f64 {
            return false;
        }
        let province = input.view.pixel[y as usize * input.width + x as usize] as usize;
        if input.kind[province] != LAND {
            return false;
        }
        if province != own || step >= 3 {
            return true;
        }
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Access rules

fn access_blocks(access: StraitRule) -> String {
    let yes = |on: bool| if on { "yes" } else { "no" };
    let block = |name: &str, army: bool, navy: bool, submarine: bool, trade: bool| {
        format!("\t{name} =\n\t{{\n\t\tarmy = {}\n\t\tnavy = {}\n\t\tsubmarine = {}\n\t\ttrade = {}\n\t}}", yes(army), yes(navy), yes(submarine), yes(trade))
    };
    let name = strait_rule_name(access);
    let army = name != "army-closed";
    let navy = name != "navy-closed";
    [
        block("contested", false, false, navy, false),
        block("enemy", false, false, navy, false),
        block("friend", army, navy, navy, true),
        block("neutral", army, navy, navy, true),
    ]
    .join("\n")
}

/// `adjacency_rules.txt` for the rules of a plan; a header comment stays when there are none.
pub fn adjacency_rules_text(rules: &[AdjacencyRule]) -> String {
    if rules.is_empty() {
        return "# No straits or canals in this world yet.\n".to_string();
    }
    let blocks: Vec<String> = rules
        .iter()
        .map(|rule| {
            let required: Vec<String> = rule.required.iter().map(usize::to_string).collect();
            format!(
                "# {}\nadjacency_rule =\n{{\n\tname = \"{}\"\n\n{}\n\n\trequired_provinces = {{ {} }}\n\n\ticon = {}\n\toffset = {{ 0 0 0 }}\n}}",
                rule.comment,
                rule.name,
                access_blocks(rule.access),
                required.join(" "),
                rule.icon
            )
        })
        .collect();
    format!("# Generated from the geography model: one rule for every named strait and canal.\n\n{}\n", blocks.join("\n\n"))
}

/// The rows of `adjacencies.csv` (header and terminator excluded) as text.
pub fn adjacency_row_text(row: &AdjacencyRow) -> String {
    let line = row.line.map_or_else(|| "-1;-1;-1;-1".to_string(), |l| format!("{};{};{};{}", l.start_x, l.start_y, l.stop_x, l.stop_y));
    let through = if row.kind == "impassable" { -1 } else { row.through };
    format!("{};{};{};{through};{line};{};{}", row.from, row.to, row.kind, row.rule, row.comment)
}

// ---------------------------------------------------------------------------------------------
// The plan

/// `planCrossings`.
pub fn plan_crossings(input: &CrossingInput<'_>) -> Result<CrossingPlan, MapError> {
    let geography = input.geography;
    let width = input.width as f64;
    let view = input.view;
    let mut notes = Vec::new();
    let mut taken = HashSet::new();
    let mut every_sea = Vec::new();
    let model_straits = plan_model_straits(input, &mut notes);
    let had_model_straits = !model_straits.is_empty();
    for candidate in model_straits {
        if !taken.insert(pair_of_ends(&candidate.triple)) {
            notes.push(note(
                "MAP_STRAIT_DUPLICATE",
                "warning",
                format!("Strait {} crosses the same two provinces as an earlier strait; its row was skipped", candidate.id),
                json!({ "straitId": candidate.id }),
            ));
            continue;
        }
        every_sea.push(candidate);
    }
    let straits = every_sea.len();
    let joined: HashSet<usize> = every_sea.iter().filter(|c| c.crossing == CrossingKind::SeaToSea).flat_map(|c| [c.triple.from, c.triple.to]).collect();
    let canals = plan_inland_sea_canals(input, &joined, &mut notes);
    let canal_count = canals.len();
    for canal in &canals {
        taken.insert(pair_of_ends(&canal.triple));
    }
    let autos = input.auto_straits_max_gap_px.map_or_else(Vec::new, |gap| plan_auto_straits(input, &taken, gap, &mut notes));
    let auto_count = autos.len();
    every_sea.extend(canals);
    every_sea.extend(autos);

    // Closest approach of every crossing, from the shores that face the channel between them.
    let count = view.count;
    let wanted: HashSet<usize> =
        every_sea.iter().flat_map(|c| c.triple.via.iter().flat_map(move |&m| [c.triple.from * count + m, c.triple.to * count + m])).collect();
    let contacts = collect_contacts(view, &wanted);
    let shore = |province: usize, via: &[usize]| -> Vec<usize> {
        via.iter().flat_map(|&member| contacts.get(&(province * count + member)).into_iter().flatten().copied()).collect()
    };
    let mut rows = Vec::new();
    let mut rules = Vec::new();
    let mut used_rules = HashSet::new();
    for candidate in &every_sea {
        let Triple { from, through, to, ref via } = candidate.triple;
        let approach = closest_approach(&shore(from, via), &shore(to, via), input.width, 300);
        let line =
            approach.map(|a| CrossingLine { start_x: a.from.0, start_y: input.height - 1 - a.from.1, stop_x: a.to.0, stop_y: input.height - 1 - a.to.1 });
        let comment = if candidate.auto { format!("Auto strait {}-{}", from + 1, to + 1) } else { comment_of(candidate.name.as_deref(), &candidate.id) };
        let mut rule = String::new();
        if !candidate.auto {
            rule = rule_name_for(&candidate.id, &mut used_rules);
            let required: BTreeSet<usize> = [from + 1, to + 1, through + 1].into();
            rules.push(AdjacencyRule {
                name: rule.clone(),
                comment: comment.clone(),
                access: candidate.rule.unwrap_or(StraitRule::Open),
                required: required.into_iter().collect(),
                icon: if candidate.crossing == CrossingKind::LandToLand { through + 1 } else { from + 1 },
            });
        }
        rows.push(AdjacencyRow { from: from + 1, to: to + 1, kind: "sea", through: through as i64 + 1, line, rule, comment });
        if let Some(approach) = approach.filter(|_| !candidate.auto) {
            let limit = f64::max(STRAIT_NARROW_LIMIT_PX, candidate.declared_width.map_or(0.0, |w| 1.5 * w * width));
            if candidate.crossing == CrossingKind::LandToLand && approach.gap > limit {
                notes.push(note(
                    "MAP_STRAIT_NOT_NARROW",
                    "warning",
                    format!(
                        "Strait {} is {} pixels wide where its shores are closest (about {} km); the base game's widest crossing is 30 pixels. Narrow the channel in the model or accept the long hop",
                        candidate.id,
                        js_round(approach.gap),
                        js_round(approach.gap * 7.114)
                    ),
                    json!({ "straitId": candidate.id, "gapPx": js_round(approach.gap) as i64, "limitPx": js_round(limit) as i64 }),
                ));
            }
        }
    }

    // Ranges: impassable rows outside the passes, forts at the passes.
    let mut blocked: Vec<(usize, String)> = Vec::new();
    let mut blocked_set: HashSet<usize> = HashSet::new();
    let mut gates: Vec<usize> = Vec::new();
    let mut gate_set: HashSet<usize> = HashSet::new();
    let mut pass_reports = Vec::new();
    let mut forts = Vec::new();
    let mut scanned = Vec::new();
    for range in &geography.ranges {
        let has_fort = range.pass_ids.iter().any(|id| geography.get_pass(id).is_some_and(|pass| pass.fort > 0.0));
        if range.barrier != RangeBarrier::Impassable && !has_fort && range.barrier != RangeBarrier::FortLine {
            continue;
        }
        scanned.push(scan_range(range, input)?);
    }
    for scan in &scanned {
        let range = scan.range;
        for (key, hit) in &scan.hits {
            if hit.gate.values().any(|&count| count >= GATE_HITS) {
                if gate_set.insert(*key) {
                    gates.push(*key);
                }
                continue;
            }
            if range.barrier == RangeBarrier::Impassable && is_wall_pair(hit, input.borders.get(*key)) && blocked_set.insert(*key) {
                blocked.push((*key, comment_of(range.name.as_deref(), &range.id)));
            }
        }
        for (position, pass) in scan.passes.iter().enumerate() {
            let mut open: Vec<(usize, usize, u32)> = Vec::new();
            for (key, hit) in &scan.hits {
                let found = hit.gate.get(&position).copied().unwrap_or(0);
                if found >= GATE_HITS {
                    let (a, b) = pair_of(*key, view.count);
                    open.push((a, b, found));
                }
            }
            open.sort_by(|x, y| y.2.cmp(&x.2).then(x.0.cmp(&y.0)).then(x.1.cmp(&y.1)));
            pass_reports.push(PassReport { id: pass.id.clone(), range: range.id.clone(), open: open.iter().take(4).map(|&(a, b, _)| (a, b)).collect() });
            let Some(&(first, second, _)) = open.first() else {
                notes.push(note(
                    "MAP_PASS_BLOCKED",
                    "warning",
                    format!(
                        "Pass {} of {} joins no two land provinces: its gap lies over water, over a single province or outside the land; units cannot use it as a gate",
                        pass.id, range.id
                    ),
                    json!({ "passId": pass.id, "rangeId": range.id }),
                ));
                continue;
            };
            if pass.fort > 0.0 {
                forts.push(FortSite { province: first, level: pass.fort, pass: pass.id.clone() });
                forts.push(FortSite { province: second, level: pass.fort, pass: pass.id.clone() });
            }
        }
    }
    // A freed pair is never blocked, whichever range blocked it first.
    blocked.retain(|(key, _)| !gate_set.contains(key));
    let mut impassable: Vec<(usize, usize, &str)> = blocked
        .iter()
        .map(|(key, comment)| {
            let (a, b) = pair_of(*key, view.count);
            (a + 1, b + 1, comment.as_str())
        })
        .collect();
    impassable.sort_by_key(|row| (row.0, row.1));
    let row_limit = input.impassable_limit.unwrap_or(IMPASSABLE_ROW_LIMIT);
    if impassable.len() > row_limit {
        return Err(MapError::new(
            "MAP_IMPASSABLE_ROW_LIMIT",
            format!(
                "The impassable ranges need {} adjacency rows; the limit is {row_limit} (the base game has 93). Narrow the ranges, raise the province size or use barrier \"fort-line\"",
                impassable.len()
            ),
            json!({ "rows": impassable.len(), "limit": row_limit }),
        ));
    }
    for &(from, to, comment) in &impassable {
        rows.push(AdjacencyRow { from, to, kind: "impassable", through: -1, line: None, rule: String::new(), comment: comment.to_string() });
    }
    let impassable_rows = impassable.len();

    // A wall that provinces straddle or that leaves a gap outside the declared passes.
    let blocked_keys: HashSet<usize> = blocked.iter().map(|(key, _)| *key).collect();
    for scan in &scanned {
        let range = scan.range;
        if range.barrier != RangeBarrier::Impassable {
            continue;
        }
        let length_px = f64::max(1.0, range.path.length * width);
        let step_t = f64::min(0.25, 4.0 / length_px);
        let mut samples = 0u64;
        let mut open = 0u64;
        let mut gaps = Vec::new();
        let mut t = 0.0;
        while t <= 1.0 {
            let at = t;
            t += step_t;
            let sample = sample_along(&range.path, geography.frame.into(), at);
            let inside_pass = scan.passes.iter().any(|pass| {
                let mut delta = (at - pass.at).abs();
                if range.path.closed && delta > 0.5 {
                    delta = 1.0 - delta;
                }
                delta <= (pass_half_window(pass, width) + 4.0) / length_px
            });
            if inside_pass {
                continue;
            }
            let line = Line { cx: sample.x * width, cy: sample.y * input.height as f64, tx: sample.tangent_x, ty: sample.tangent_y };
            // The provinces that meet at the line here: the nearest pixel on each side of it.
            let (Some(a), Some(b)) = (beside_line(input, line, 1.0), beside_line(input, line, -1.0)) else { continue };
            if input.kind[a] != LAND || input.kind[b] != LAND {
                continue;
            }
            // A pair of provinces freed at a gate is a whole border; all of it counts as the gate.
            if a != b && gate_set.contains(&pair_key(a, b, view.count)) {
                continue;
            }
            // One province on both sides is a way across only where it reaches on into the land of
            // both sides; a sliver of the line that ends at water on one side leads nowhere.
            if a == b && !(reaches_on(input, line, 1.0, a) && reaches_on(input, line, -1.0, a)) {
                continue;
            }
            samples += 1;
            if a == b || !blocked_keys.contains(&pair_key(a, b, view.count)) {
                open += 1;
                gaps.push(js_round(at * 1000.0) / 1000.0);
            }
        }
        if open > 0 {
            gaps.truncate(8);
            notes.push(note(
                "MAP_RANGE_NOT_CLOSED",
                "warning",
                format!(
                    "Wall {} leaves {open} of {samples} sampled points open outside its declared passes (a province straddles the line, or the border does not follow it); those points can be crossed on foot",
                    range.id
                ),
                json!({ "rangeId": range.id, "samples": samples, "open": open, "at": gaps }),
            ));
        }
    }

    let walls = scanned.iter().filter(|scan| scan.range.barrier == RangeBarrier::Impassable).count();
    notes.push(note(
        "MAP_CROSSINGS_PLANNED",
        "info",
        format!(
            "Wrote {} model strait(s), {canal_count} canal(s), {auto_count} automatic strait(s) and {impassable_rows} impassable row(s) for {walls} wall range(s); {} pass(es) open, {} fort site(s)",
            if had_model_straits { straits } else { 0 },
            pass_reports.len(),
            forts.len()
        ),
        json!({ "straits": straits, "canals": canal_count, "autoStraits": auto_count, "impassableRows": impassable_rows }),
    ));
    Ok(CrossingPlan {
        rows,
        rules,
        notes,
        forts,
        summary: CrossingSummary { straits, auto_straits: auto_count, canals: canal_count, impassable_rows, ranges: scanned.len(), passes: pass_reports.len() },
        passes: pass_reports,
        blocked: blocked.iter().map(|(key, _)| pair_of(*key, view.count)).collect(),
        gates: gates.iter().map(|&key| pair_of(key, view.count)).collect(),
    })
}
