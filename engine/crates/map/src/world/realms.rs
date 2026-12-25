//! Ported from `src/hoi4_agent_tools/map/world-realms.ts`.
//!
//! Workspace-owned countries in a generated world (ADR 0069): realm points and polygons resolved
//! to provinces, and the rule for land that no realm reached.
//!
//! Province and realm numbers are `usize` (a province is its index in the generated province
//! arrays). The TS `Set`s of provinces are `BTreeSet`s: they are only tested for membership, except
//! the set `coveredProvinces` returns, which the TS builds in ascending province order and the
//! claim loop walks in that order, as a `BTreeSet` does. `owner` and `forced` are
//! [`OrderedMap`]s, because the world generator walks them in insertion order.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};

use super::spec::{RealmIslands, WorldPoint, WorldPolygon, WorldRealms};
use crate::model::{MapError, OrderedMap};
use crate::parse::text::{js_number, json_number};
use crate::relief::math::js_round;

/// `Math.hypot(a, b)` as V8 computes it (scaled by the larger magnitude, Kahan-summed squares),
/// which can differ from the correctly rounded `f64::hypot` in the last bit.
pub fn js_hypot(a: f64, b: f64) -> f64 {
    let values = [a.abs(), b.abs()];
    let mut max = 0.0_f64;
    let mut any_nan = false;
    for value in values {
        if value.is_nan() {
            any_nan = true;
        } else if value > max {
            max = value;
        }
    }
    if max == f64::INFINITY {
        return f64::INFINITY;
    }
    if any_nan {
        return f64::NAN;
    }
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    let mut compensation = 0.0_f64;
    for value in values {
        let scaled = if value.is_nan() { 0.0 } else { value / max };
        let summand = scaled * scaled - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

/// `RealmRaster`: the province raster the realm rules read.
pub struct RealmRaster<'a> {
    pub width: usize,
    pub height: usize,
    /// Province index of every pixel.
    pub pixel_province: &'a [i32],
    pub province_size: &'a [usize],
    pub is_land: &'a dyn Fn(usize) -> bool,
}

impl RealmRaster<'_> {
    /// `isLand` of a province number as read from `pixelProvince` (a negative number is no
    /// province, as `kind[-1]` is `undefined` in the TS).
    fn land(&self, province: i32) -> bool {
        province >= 0 && (self.is_land)(province as usize)
    }
}

/// `RealmRules`.
#[derive(Clone, Debug)]
pub struct RealmRules {
    /// Capital province of each realm, in list order.
    pub capitals: Vec<usize>,
    /// Provinces a realm must own: its capital, seeds and claims, in insertion order.
    pub forced: OrderedMap<usize, usize>,
    /// Provinces each realm must not own.
    pub excluded: Vec<BTreeSet<usize>>,
    /// Land no realm owns.
    pub unowned: BTreeSet<usize>,
}

/// `inside`: even-odd point in polygon.
fn inside(x: f64, y: f64, polygon: &[WorldPoint]) -> bool {
    let mut result = false;
    let mut previous = polygon.len().wrapping_sub(1);
    for index in 0..polygon.len() {
        let (a, b) = (polygon[index], polygon[previous]);
        if (a.y > y) != (b.y > y) && x < ((b.x - a.x) * (y - a.y)) / (b.y - a.y) + a.x {
            result = !result;
        }
        previous = index;
    }
    result
}

/// `Math.min(...values)` (`Infinity` for none, NaN wins).
fn min_of(values: impl Iterator<Item = f64>) -> f64 {
    values.fold(f64::INFINITY, super::edge::js_min)
}

/// `Math.max(...values)` (`-Infinity` for none, NaN wins).
fn max_of(values: impl Iterator<Item = f64>) -> f64 {
    values.fold(f64::NEG_INFINITY, super::edge::js_max)
}

/// `coveredProvinces`: land provinces with more than half their pixels inside any of the polygons.
fn covered_provinces(polygons: &[WorldPolygon], raster: &RealmRaster) -> BTreeSet<usize> {
    let mut counts: BTreeMap<i32, usize> = BTreeMap::new();
    let mut pixels: HashSet<usize> = HashSet::new();
    for polygon in polygons {
        let left = super::edge::js_max(0.0, min_of(polygon.iter().map(|p| p.x)).floor());
        let right = super::edge::js_min(raster.width as f64 - 1.0, max_of(polygon.iter().map(|p| p.x)).ceil());
        let top = super::edge::js_max(0.0, min_of(polygon.iter().map(|p| p.y)).floor());
        let bottom = super::edge::js_min(raster.height as f64 - 1.0, max_of(polygon.iter().map(|p| p.y)).ceil());
        let mut y = top;
        while y <= bottom {
            let mut x = left;
            while x <= right {
                let pixel = y as usize * raster.width + x as usize;
                if !pixels.contains(&pixel) && inside(x + 0.5, y + 0.5, polygon) {
                    pixels.insert(pixel);
                    *counts.entry(raster.pixel_province[pixel]).or_insert(0) += 1;
                }
                x += 1.0;
            }
            y += 1.0;
        }
    }
    let mut covered = BTreeSet::new();
    for (&province, &count) in &counts {
        if raster.land(province) && raster.province_size.get(province as usize).is_some_and(|&size| count * 2 > size) {
            covered.insert(province as usize);
        }
    }
    covered
}

fn point_json(point: WorldPoint) -> Value {
    json!({ "x": json_number(point.x), "y": json_number(point.y) })
}

/// `pointProvince`: the land province under a realm point, or a refusal.
fn point_province(tag: &str, role: &str, point: WorldPoint, raster: &RealmRaster) -> Result<usize, MapError> {
    let x = point.x.floor();
    let y = point.y.floor();
    if x < 0.0 || y < 0.0 || x >= raster.width as f64 || y >= raster.height as f64 {
        return Err(MapError::new(
            "MAP_WORLD_REALM_POINT_OUTSIDE",
            format!("The {role} of {tag} lies outside the {}x{} world", raster.width, raster.height),
            json!({ "tag": tag, "role": role, "point": point_json(point) }),
        ));
    }
    let province = raster.pixel_province[y as usize * raster.width + x as usize];
    if !raster.land(province) {
        return Err(MapError::new(
            "MAP_WORLD_REALM_POINT_WATER",
            format!("The {role} of {tag} lies in water"),
            json!({ "tag": tag, "role": role, "point": point_json(point) }),
        ));
    }
    Ok(province as usize)
}

/// Two points of different realms closer than this many pixels cannot get a province each.
pub const REALM_POINT_MIN_SEPARATION_PX: f64 = 10.0;

/// How far from a point in water the nearest land is searched, in pixels.
const NEAREST_LAND_REACH_PX: i64 = 80;

/// `RealmPointProblem.nearestLand`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NearestLand {
    pub x: i64,
    pub y: i64,
    pub distance: f64,
}

/// `RealmPointProblem`. `code` is one of `MAP_WORLD_REALM_POINT_OUTSIDE`,
/// `MAP_WORLD_REALM_POINT_WATER`, `MAP_WORLD_REALM_POINT_CONFLICT` and
/// `MAP_WORLD_REALM_POINTS_TOO_CLOSE`; `role` is `capital` or `seed`.
#[derive(Clone, Debug, PartialEq)]
pub struct RealmPointProblem {
    pub code: &'static str,
    pub tag: String,
    pub role: &'static str,
    pub point: WorldPoint,
    pub message: String,
    /// For a point in water: the nearest land pixel within reach.
    pub nearest_land: Option<NearestLand>,
    /// For a conflict or a pair too close: the other realm.
    pub other_tag: Option<String>,
    pub other_point: Option<WorldPoint>,
    pub distance: Option<f64>,
}

impl RealmPointProblem {
    fn new(code: &'static str, tag: &str, role: &'static str, point: WorldPoint, message: String) -> Self {
        Self { code, tag: tag.to_owned(), role, point, message, nearest_land: None, other_tag: None, other_point: None, distance: None }
    }

    /// The problem as the TS object serialises, keys in its construction order.
    pub fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("code".into(), json!(self.code));
        object.insert("tag".into(), json!(self.tag));
        object.insert("role".into(), json!(self.role));
        object.insert("point".into(), point_json(self.point));
        if let Some(other) = &self.other_tag {
            object.insert("otherTag".into(), json!(other));
        }
        if let Some(other) = self.other_point {
            object.insert("otherPoint".into(), point_json(other));
        }
        if let Some(distance) = self.distance {
            object.insert("distance".into(), json_number(distance));
        }
        object.insert("message".into(), json!(self.message));
        if let Some(near) = self.nearest_land {
            object.insert("nearestLand".into(), json!({ "x": near.x, "y": near.y, "distance": json_number(near.distance) }));
        }
        Value::Object(object)
    }
}

/// `RealmPointRaster`: the generated surface before any province exists.
pub struct RealmPointRaster<'a> {
    pub width: usize,
    pub height: usize,
    /// True on land pixels.
    pub land: &'a dyn Fn(usize) -> bool,
}

/// One capital or seed of a realm list.
struct RealmPoint<'a> {
    tag: &'a str,
    role: &'static str,
    point: WorldPoint,
    index: usize,
}

/// `nearestLand` of `checkRealmPoints`: the closest land pixel within [`NEAREST_LAND_REACH_PX`].
fn nearest_land(point: WorldPoint, raster: &RealmPointRaster) -> Option<NearestLand> {
    let cx = point.x.floor() as i64;
    let cy = point.y.floor() as i64;
    let mut best: Option<NearestLand> = None;
    for radius in 1..=NEAREST_LAND_REACH_PX {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx.abs().max(dy.abs()) != radius {
                    continue;
                }
                let x = cx + dx;
                let y = cy + dy;
                if x < 0 || y < 0 || x >= raster.width as i64 || y >= raster.height as i64 {
                    continue;
                }
                if !(raster.land)(y as usize * raster.width + x as usize) {
                    continue;
                }
                let distance = js_hypot(dx as f64, dy as f64);
                if best.is_none_or(|current| distance < current.distance) {
                    best = Some(NearestLand { x, y, distance });
                }
            }
        }
        if let Some(found) = best
            && found.distance <= radius as f64
        {
            return Some(found);
        }
    }
    best
}

/// `Array.prototype.some` over an optional polygon list.
fn any_polygon(polygons: Option<&Vec<WorldPolygon>>, x: f64, y: f64) -> bool {
    polygons.is_some_and(|list| list.iter().any(|polygon| inside(x, y, polygon)))
}

/// `checkRealmPoints`: check every capital and seed against the generated surface before any
/// province exists, and return all problems at once: a point outside the frame or in water (with
/// the nearest land), a point inside the unowned area, its own exclusion or another realm's claim,
/// and points of different realms closer than [`REALM_POINT_MIN_SEPARATION_PX`]. Points of one
/// realm may share a province; points of different realms each get their own province (ADR 0073).
pub fn check_realm_points(realms: &WorldRealms, raster: &RealmPointRaster) -> Vec<RealmPointProblem> {
    let mut problems = Vec::new();
    let mut points: Vec<RealmPoint> = Vec::new();
    for (index, realm) in realms.list.iter().enumerate() {
        points.push(RealmPoint { tag: &realm.tag, role: "capital", point: realm.capital, index });
        for seed in realm.seeds.iter().flatten() {
            points.push(RealmPoint { tag: &realm.tag, role: "seed", point: *seed, index });
        }
    }
    for RealmPoint { tag, role, point, index } in &points {
        let (tag, role, point, index) = (*tag, *role, *point, *index);
        let x = point.x.floor();
        let y = point.y.floor();
        if x < 0.0 || y < 0.0 || x >= raster.width as f64 || y >= raster.height as f64 {
            problems.push(RealmPointProblem::new(
                "MAP_WORLD_REALM_POINT_OUTSIDE",
                tag,
                role,
                point,
                format!("The {role} of {tag} lies outside the {}x{} world", raster.width, raster.height),
            ));
            continue;
        }
        if !(raster.land)(y as usize * raster.width + x as usize) {
            let near = nearest_land(point, raster);
            let suffix = match near {
                None => String::new(),
                Some(near) => format!("; the nearest land is ({}, {}), {} px away", near.x, near.y, js_number(js_round(near.distance))),
            };
            let mut problem = RealmPointProblem::new(
                "MAP_WORLD_REALM_POINT_WATER",
                tag,
                role,
                point,
                format!("The {role} of {tag} at ({}, {}) lies in water{suffix}", js_number(x), js_number(y)),
            );
            problem.nearest_land = near;
            problems.push(problem);
            continue;
        }
        let px = x + 0.5;
        let py = y + 0.5;
        let realm = &realms.list[index];
        let place = format!("{role} of {tag} at ({}, {})", js_number(x), js_number(y));
        if any_polygon(realms.unowned.as_ref(), px, py) {
            problems.push(RealmPointProblem::new("MAP_WORLD_REALM_POINT_CONFLICT", tag, role, point, format!("The {place} lies in the unowned area")));
        } else if any_polygon(realm.exclude.as_ref(), px, py) {
            problems.push(RealmPointProblem::new("MAP_WORLD_REALM_POINT_CONFLICT", tag, role, point, format!("The {place} lies in its own exclusion")));
        } else {
            for (other_index, other) in realms.list.iter().enumerate() {
                if other_index == index {
                    continue;
                }
                if any_polygon(other.claim.as_ref(), px, py) {
                    let mut problem =
                        RealmPointProblem::new("MAP_WORLD_REALM_POINT_CONFLICT", tag, role, point, format!("The {place} lies in a claim of {}", other.tag));
                    problem.other_tag = Some(other.tag.clone());
                    problems.push(problem);
                    break;
                }
            }
        }
    }
    // Points of different realms that are too close to each have a province of their own.
    for a in 0..points.len() {
        for b in a + 1..points.len() {
            let (left, right) = (&points[a], &points[b]);
            if left.index == right.index {
                continue;
            }
            let distance = js_hypot(left.point.x - right.point.x, left.point.y - right.point.y);
            if distance >= REALM_POINT_MIN_SEPARATION_PX {
                continue;
            }
            let apart = js_round(distance * 10.0) / 10.0;
            let mut problem = RealmPointProblem::new(
                "MAP_WORLD_REALM_POINTS_TOO_CLOSE",
                left.tag,
                left.role,
                left.point,
                format!(
                    "The {} of {} and the {} of {} are {} px apart; points of different realms need {} px to get a province each",
                    left.role,
                    left.tag,
                    right.role,
                    right.tag,
                    js_number(apart),
                    js_number(REALM_POINT_MIN_SEPARATION_PX)
                ),
            );
            problem.other_tag = Some(right.tag.to_owned());
            problem.other_point = Some(right.point);
            problem.distance = Some(apart);
            problems.push(problem);
        }
    }
    problems
}

/// `realmPointsError`: one error for all point problems; the first one's code, every problem in
/// `details.problems`. Call it with at least one problem.
pub fn realm_points_error(problems: &[RealmPointProblem]) -> MapError {
    let first = &problems[0];
    let many = problems.len() != 1;
    let code = if many { "MAP_WORLD_REALM_POINTS_INVALID" } else { first.code };
    let message = if many {
        let listed: Vec<&str> = problems.iter().take(6).map(|problem| problem.message.as_str()).collect();
        format!("{} realm points cannot be placed: {}{}", problems.len(), listed.join("; "), if problems.len() > 6 { "; ..." } else { "" })
    } else {
        first.message.clone()
    };
    MapError::new(code, message, json!({ "problems": problems.iter().take(500).map(RealmPointProblem::to_json).collect::<Vec<_>>(), "count": problems.len() }))
}

/// `resolveRealmRules`: realm points and polygons resolved to provinces.
pub fn resolve_realm_rules(realms: &WorldRealms, raster: &RealmRaster) -> Result<RealmRules, MapError> {
    let unowned = realms.unowned.as_ref().map_or_else(BTreeSet::new, |polygons| covered_provinces(polygons, raster));
    let excluded: Vec<BTreeSet<usize>> =
        realms.list.iter().map(|realm| realm.exclude.as_ref().map_or_else(BTreeSet::new, |polygons| covered_provinces(polygons, raster))).collect();
    let mut forced: OrderedMap<usize, usize> = OrderedMap::default();
    let claimed_by =
        |forced: &OrderedMap<usize, usize>, province: usize| -> String { realms.list[*forced.get(&province).expect("a forced province")].tag.clone() };
    let conflict = |tag: &str, role: &str, other: &str, details: Vec<(&str, Value)>| {
        let mut object = serde_json::Map::new();
        object.insert("tag".into(), json!(tag));
        object.insert("role".into(), json!(role));
        for (key, value) in details {
            object.insert(key.into(), value);
        }
        MapError::new("MAP_WORLD_REALM_POINT_CONFLICT", format!("The {role} of {tag} lies in land {other}"), Value::Object(object))
    };
    let mut capitals: Vec<usize> = Vec::new();
    // Points first, so a claim that covers another realm's point names that point.
    for (index, realm) in realms.list.iter().enumerate() {
        let mut points: Vec<(&'static str, WorldPoint)> = vec![("capital", realm.capital)];
        points.extend(realm.seeds.iter().flatten().map(|seed| ("seed", *seed)));
        for (role, point) in points {
            let province = point_province(&realm.tag, role, point, raster)?;
            if unowned.contains(&province) {
                return Err(conflict(&realm.tag, role, "marked unowned", vec![("point", point_json(point)), ("province", json!(province))]));
            }
            if excluded[index].contains(&province) {
                return Err(conflict(&realm.tag, role, "its own exclusion covers", vec![("point", point_json(point)), ("province", json!(province))]));
            }
            if let Some(&holder) = forced.get(&province)
                && holder != index
            {
                let other = claimed_by(&forced, province);
                return Err(conflict(
                    &realm.tag,
                    role,
                    &format!("that a point of {other} names"),
                    vec![("point", point_json(point)), ("province", json!(province)), ("otherTag", json!(other))],
                ));
            }
            forced.set(province, index);
            if role == "capital" {
                capitals.push(province);
            }
        }
    }
    for (index, realm) in realms.list.iter().enumerate() {
        let Some(claim) = &realm.claim else { continue };
        for province in covered_provinces(claim, raster) {
            let holder = forced.get(&province).copied();
            if unowned.contains(&province) || excluded[index].contains(&province) {
                return Err(MapError::new(
                    "MAP_WORLD_REALM_CLAIM_OVERLAP",
                    format!(
                        "A claim of {} covers land that is {}",
                        realm.tag,
                        if unowned.contains(&province) { "marked unowned" } else { "in its own exclusion" }
                    ),
                    json!({ "tag": realm.tag, "province": province }),
                ));
            }
            if let Some(holder) = holder
                && holder != index
            {
                let other = claimed_by(&forced, province);
                return Err(MapError::new(
                    "MAP_WORLD_REALM_CLAIM_OVERLAP",
                    format!("A claim of {} covers land that {other} claims or names", realm.tag),
                    json!({ "tag": realm.tag, "otherTag": other, "province": province }),
                ));
            }
            forced.set(province, index);
        }
    }
    Ok(RealmRules { capitals, forced, excluded, unowned })
}

/// The input of [`assign_unreached_realm_land`].
pub struct UnreachedRealmLand<'a> {
    pub land_ids: &'a [usize],
    pub owner: &'a mut OrderedMap<usize, usize>,
    pub unowned: &'a mut BTreeSet<usize>,
    pub capitals: &'a [usize],
    pub excluded: &'a [BTreeSet<usize>],
    pub islands: RealmIslands,
    pub part: &'a dyn Fn(usize) -> usize,
    pub center: &'a dyn Fn(usize) -> WorldPoint,
}

/// `assignUnreachedRealmLand`: land growth did not reach: a landmass that a realm already holds
/// goes to the nearest realm that may own it; a landmass without any realm follows the island
/// rule.
pub fn assign_unreached_realm_land(input: UnreachedRealmLand) {
    let UnreachedRealmLand { land_ids, owner, unowned, capitals, excluded, islands, part, center } = input;
    let held: HashSet<usize> = owner.keys().map(|&id| part(id)).collect();
    let distance = |a: WorldPoint, b: WorldPoint| (a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y);
    let nearest = |point: WorldPoint, allowed: &dyn Fn(usize) -> bool| -> Option<usize> {
        let mut best = None;
        let mut best_distance = f64::INFINITY;
        for (realm, &capital) in capitals.iter().enumerate() {
            if !allowed(realm) {
                continue;
            }
            let next = distance(point, center(capital));
            if next < best_distance {
                best = Some(realm);
                best_distance = next;
            }
        }
        best
    };
    let pending: Vec<usize> = land_ids.iter().copied().filter(|id| !owner.contains(id) && !unowned.contains(id)).collect();
    let mut part_owner: HashMap<usize, Option<usize>> = HashMap::new();
    if islands == RealmIslands::OneOwner {
        let mut members: OrderedMap<usize, Vec<usize>> = OrderedMap::default();
        for &id in &pending {
            if !held.contains(&part(id)) {
                members.entry(part(id), Vec::new).push(id);
            }
        }
        for (&part_id, ids) in members.iter() {
            let (mut sum_x, mut sum_y) = (0.0, 0.0);
            for &id in ids {
                let at = center(id);
                sum_x += at.x;
                sum_y += at.y;
            }
            let mean = WorldPoint { x: sum_x / ids.len() as f64, y: sum_y / ids.len() as f64 };
            part_owner.insert(part_id, nearest(mean, &|_| true));
        }
    }
    for id in pending {
        let allowed = |realm: usize| !excluded[realm].contains(&id);
        let island = !held.contains(&part(id));
        if island && islands == RealmIslands::Unowned {
            unowned.insert(id);
            continue;
        }
        let preferred = if island { part_owner.get(&part(id)).copied().flatten() } else { None };
        let realm = match preferred {
            Some(preferred) if allowed(preferred) => Some(preferred),
            _ => nearest(center(id), &allowed),
        };
        match realm {
            None => {
                unowned.insert(id);
            }
            Some(realm) => owner.set(id, realm),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::spec::WorldRealm;

    /// A 512 x 256 raster cut into 32 x 32 cells, one province each; land where the cell centre
    /// lies in one of two boxes (the world of `map-world-realms.test.ts`).
    struct World {
        width: usize,
        height: usize,
        pixel_province: Vec<i32>,
        sizes: Vec<usize>,
        land: Vec<bool>,
    }

    fn in_box(x: f64, y: f64, b: (f64, f64, f64, f64)) -> bool {
        x >= b.0 && x < b.2 && y >= b.1 && y < b.3
    }

    fn world() -> World {
        let (width, height, cell) = (512_usize, 256_usize, 32_usize);
        let columns = width / cell;
        let mut pixel_province = vec![0_i32; width * height];
        for y in 0..height {
            for x in 0..width {
                pixel_province[y * width + x] = ((y / cell) * columns + x / cell) as i32;
            }
        }
        let count = columns * (height / cell);
        let sizes = vec![cell * cell; count];
        let land = (0..count)
            .map(|id| {
                let (cx, cy) = (((id % columns) * cell + cell / 2) as f64, ((id / columns) * cell + cell / 2) as f64);
                in_box(cx, cy, (24.0, 24.0, 360.0, 232.0)) || in_box(cx, cy, (400.0, 64.0, 488.0, 192.0))
            })
            .collect();
        World { width, height, pixel_province, sizes, land }
    }

    fn pt(x: f64, y: f64) -> WorldPoint {
        WorldPoint { x, y }
    }

    fn bx(left: f64, top: f64, right: f64, bottom: f64) -> WorldPolygon {
        vec![pt(left, top), pt(right, top), pt(right, bottom), pt(left, bottom)]
    }

    fn realm(tag: &str, x: f64, y: f64) -> WorldRealm {
        WorldRealm { tag: tag.into(), capital: pt(x, y), seeds: None, claim: None, exclude: None }
    }

    fn realms(list: Vec<WorldRealm>) -> WorldRealms {
        WorldRealms { list, unowned: None, islands: None }
    }

    fn resolve(realms: &WorldRealms) -> Result<RealmRules, MapError> {
        let w = world();
        let is_land = |id: usize| w.land[id];
        resolve_realm_rules(
            realms,
            &RealmRaster { width: w.width, height: w.height, pixel_province: &w.pixel_province, province_size: &w.sizes, is_land: &is_land },
        )
    }

    fn problems(realms: &WorldRealms) -> Vec<RealmPointProblem> {
        let w = world();
        let land = |pixel: usize| w.land[w.pixel_province[pixel] as usize];
        check_realm_points(realms, &RealmPointRaster { width: w.width, height: w.height, land: &land })
    }

    fn province_at(x: usize, y: usize) -> usize {
        let w = world();
        w.pixel_province[y * w.width + x] as usize
    }

    #[test]
    fn hypot_follows_v8_and_is_exact_for_pythagorean_triples() {
        assert_eq!(js_hypot(3.0, 4.0), 5.0);
        assert_eq!(js_hypot(0.0, 0.0), 0.0);
        assert_eq!(js_hypot(-5.0, 0.0), 5.0);
        assert_eq!(js_hypot(1.0, 1.0), std::f64::consts::SQRT_2);
        assert!(js_hypot(f64::NAN, 1.0).is_nan());
        assert_eq!(js_hypot(f64::NAN, f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn resolves_the_capitals_and_the_forced_claims_in_insertion_order() {
        let mut second = realm("BBB", 300.0, 128.0);
        second.claim = Some(vec![bx(200.0, 30.0, 260.0, 110.0)]);
        let mut list = realms(vec![realm("AAA", 80.0, 128.0), second]);
        list.unowned = Some(vec![bx(150.0, 170.0, 230.0, 230.0)]);
        let rules = resolve(&list).unwrap();
        assert_eq!(rules.capitals, vec![province_at(80, 128), province_at(300, 128)]);
        assert_eq!(rules.forced.get(&province_at(80, 128)), Some(&0));
        assert_eq!(rules.forced.get(&province_at(230, 70)), Some(&1));
        // The points come first, then the claim's provinces in ascending order.
        let order: Vec<usize> = rules.forced.keys().copied().collect();
        assert_eq!(&order[..2], &[province_at(80, 128), province_at(300, 128)]);
        assert!(order[2..].windows(2).all(|pair| pair[0] < pair[1]));
        // The unowned box covers whole land cells only when most of the cell is inside it.
        assert!(rules.unowned.contains(&province_at(190, 200)));
        assert!(!rules.unowned.contains(&province_at(80, 128)));
    }

    #[test]
    fn refuses_points_in_water_outside_the_world_unowned_land_and_an_own_exclusion() {
        let water = resolve(&realms(vec![realm("AAA", 380.0, 10.0)])).unwrap_err();
        assert_eq!(water.code, "MAP_WORLD_REALM_POINT_WATER");
        assert_eq!(water.message, "The capital of AAA lies in water");
        let outside = resolve(&realms(vec![realm("AAA", 900.0, 10.0)])).unwrap_err();
        assert_eq!(outside.code, "MAP_WORLD_REALM_POINT_OUTSIDE");
        assert_eq!(outside.message, "The capital of AAA lies outside the 512x256 world");
        let mut in_unowned = realms(vec![realm("AAA", 190.0, 200.0)]);
        in_unowned.unowned = Some(vec![bx(150.0, 170.0, 230.0, 230.0)]);
        let error = resolve(&in_unowned).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_REALM_POINT_CONFLICT");
        assert_eq!(error.message, "The capital of AAA lies in land marked unowned");
        let mut own = realm("AAA", 80.0, 128.0);
        own.exclude = Some(vec![bx(40.0, 90.0, 120.0, 160.0)]);
        let error = resolve(&realms(vec![own])).unwrap_err();
        assert_eq!(error.message, "The capital of AAA lies in land its own exclusion covers");
    }

    #[test]
    fn refuses_a_seed_on_the_province_of_another_realm_and_names_it() {
        let mut second = realm("BBB", 300.0, 128.0);
        second.seeds = Some(vec![pt(80.0, 128.0)]);
        let error = resolve(&realms(vec![realm("AAA", 80.0, 128.0), second])).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_REALM_POINT_CONFLICT");
        assert_eq!(error.message, "The seed of BBB lies in land that a point of AAA names");
        assert_eq!(error.details["otherTag"], "AAA");
        assert_eq!(error.details["role"], "seed");
    }

    #[test]
    fn refuses_overlapping_claims_and_a_claim_over_unowned_land() {
        let mut a = realm("AAA", 80.0, 128.0);
        a.claim = Some(vec![bx(150.0, 40.0, 260.0, 120.0)]);
        let mut b = realm("BBB", 300.0, 128.0);
        b.claim = Some(vec![bx(200.0, 40.0, 280.0, 120.0)]);
        let error = resolve(&realms(vec![a, b])).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_REALM_CLAIM_OVERLAP");
        assert!(error.message.starts_with("A claim of BBB covers land that AAA claims or names"));
        let mut claimer = realm("AAA", 80.0, 128.0);
        claimer.claim = Some(vec![bx(150.0, 170.0, 230.0, 230.0)]);
        let mut list = realms(vec![claimer]);
        list.unowned = Some(vec![bx(150.0, 170.0, 230.0, 230.0)]);
        let error = resolve(&list).unwrap_err();
        assert_eq!(error.code, "MAP_WORLD_REALM_CLAIM_OVERLAP");
        assert_eq!(error.message, "A claim of AAA covers land that is marked unowned");
    }

    #[test]
    fn reports_every_realm_point_problem_in_one_run() {
        let mut many = realms(vec![realm("AAA", 80.0, 128.0), realm("BBB", 84.0, 128.0), realm("CCC", 440.0, 20.0), realm("DDD", 190.0, 200.0)]);
        many.unowned = Some(vec![bx(150.0, 170.0, 230.0, 230.0)]);
        let found = problems(&many);
        let mut codes: Vec<(&str, &str)> = found.iter().map(|problem| (problem.code, problem.tag.as_str())).collect();
        codes.sort_unstable();
        assert_eq!(codes, vec![("MAP_WORLD_REALM_POINTS_TOO_CLOSE", "AAA"), ("MAP_WORLD_REALM_POINT_CONFLICT", "DDD"), ("MAP_WORLD_REALM_POINT_WATER", "CCC")]);
        let water = found.iter().find(|problem| problem.tag == "CCC").unwrap();
        assert!(water.nearest_land.unwrap().distance > 0.0);
        let close = found.iter().find(|problem| problem.code == "MAP_WORLD_REALM_POINTS_TOO_CLOSE").unwrap();
        assert_eq!(close.other_tag.as_deref(), Some("BBB"));
        assert_eq!(close.distance, Some(4.0));
        let error = realm_points_error(&found);
        assert_eq!(error.code, "MAP_WORLD_REALM_POINTS_INVALID");
        assert_eq!(error.details["count"], 3);
        assert_eq!(error.details["problems"].as_array().unwrap().len(), 3);
        assert!(error.message.starts_with("3 realm points cannot be placed: "));
        assert!(!error.message.ends_with("..."));
    }

    #[test]
    fn keeps_a_single_problem_under_its_own_code() {
        let found = problems(&realms(vec![realm("AAA", 440.0, 20.0)]));
        assert_eq!(found.len(), 1);
        let error = realm_points_error(&found);
        assert_eq!(error.code, "MAP_WORLD_REALM_POINT_WATER");
        assert!(error.message.starts_with("The capital of AAA at (440, 20) lies in water; the nearest land is ("));
        assert!(error.message.ends_with(" px away"));
        let near = found[0].nearest_land.unwrap();
        assert!(near.distance <= 80.0);
        assert!(in_box(near.x as f64, near.y as f64, (400.0, 64.0, 488.0, 192.0)));
    }

    #[test]
    fn points_of_one_realm_may_share_a_province_but_other_realms_need_ten_pixels() {
        let mut same = realm("AAA", 80.0, 128.0);
        same.seeds = Some(vec![pt(82.0, 128.0)]);
        assert!(problems(&realms(vec![same])).is_empty());
        let close = problems(&realms(vec![realm("AAA", 80.0, 128.0), realm("BBB", 89.5, 128.0)]));
        assert_eq!(close.len(), 1);
        assert_eq!(close[0].distance, Some(9.5));
        assert!(close[0].message.contains("are 9.5 px apart; points of different realms need 10 px to get a province each"));
        assert!(problems(&realms(vec![realm("AAA", 80.0, 128.0), realm("BBB", 90.0, 128.0)])).is_empty());
    }

    fn assigned(islands: RealmIslands, exclude_island: bool) -> (OrderedMap<usize, usize>, BTreeSet<usize>) {
        let w = world();
        let columns = w.width / 32;
        // The mainland cells of x 24..360 are one landmass (part 0), the island cells another (part 1).
        let land_ids: Vec<usize> = (0..w.land.len()).filter(|&id| w.land[id]).collect();
        let part = move |id: usize| if (id % columns) * 32 >= 384 { 1 } else { 0 };
        let center = move |id: usize| pt(((id % columns) * 32 + 16) as f64, ((id / columns) * 32 + 16) as f64);
        let capitals = vec![province_at(80, 128), province_at(300, 128)];
        let mut owner: OrderedMap<usize, usize> = OrderedMap::default();
        owner.set(capitals[0], 0);
        owner.set(capitals[1], 1);
        let mut unowned = BTreeSet::new();
        let mut excluded = vec![BTreeSet::new(), BTreeSet::new()];
        if exclude_island {
            for &id in &land_ids {
                if part(id) == 1 {
                    excluded[1].insert(id);
                }
            }
        }
        assign_unreached_realm_land(UnreachedRealmLand {
            land_ids: &land_ids,
            owner: &mut owner,
            unowned: &mut unowned,
            capitals: &capitals,
            excluded: &excluded,
            islands,
            part: &part,
            center: &center,
        });
        (owner, unowned)
    }

    #[test]
    fn applies_the_island_rules() {
        let w = world();
        let island: Vec<usize> = (0..w.land.len()).filter(|&id| w.land[id] && (id % 16) * 32 >= 384).collect();
        assert!(!island.is_empty());
        // `nearest`: the island goes to the closer capital (the second realm, at x 300).
        let (owner, unowned) = assigned(RealmIslands::Nearest, false);
        assert!(island.iter().all(|id| owner.get(id) == Some(&1)));
        assert!(unowned.is_empty());
        // `unowned`: nobody owns the island, and the mainland follows the nearest capital.
        let (owner, unowned) = assigned(RealmIslands::Unowned, false);
        assert!(island.iter().all(|id| unowned.contains(id) && !owner.contains(id)));
        // `one-owner`: the whole island goes to the nearest capital of its centre.
        let (owner, _) = assigned(RealmIslands::OneOwner, false);
        assert!(island.iter().all(|id| owner.get(id) == Some(&1)));
        // An exclusion over the island sends it to the other country.
        let (owner, _) = assigned(RealmIslands::OneOwner, true);
        assert!(island.iter().all(|id| owner.get(id) == Some(&0)));
        let (owner, _) = assigned(RealmIslands::Nearest, true);
        assert!(island.iter().all(|id| owner.get(id) == Some(&0)));
    }

    #[test]
    fn land_nobody_may_own_stays_unowned() {
        let w = world();
        let land_ids: Vec<usize> = (0..w.land.len()).filter(|&id| w.land[id]).collect();
        let part = |_: usize| 0;
        let center = |id: usize| pt(id as f64, 0.0);
        let capitals = vec![land_ids[0]];
        let excluded = vec![land_ids.iter().copied().collect::<BTreeSet<usize>>()];
        let mut owner: OrderedMap<usize, usize> = OrderedMap::default();
        owner.set(capitals[0], 0);
        let mut unowned = BTreeSet::new();
        assign_unreached_realm_land(UnreachedRealmLand {
            land_ids: &land_ids,
            owner: &mut owner,
            unowned: &mut unowned,
            capitals: &capitals,
            excluded: &excluded,
            islands: RealmIslands::Nearest,
            part: &part,
            center: &center,
        });
        assert_eq!(unowned.len(), land_ids.len() - 1);
    }
}
