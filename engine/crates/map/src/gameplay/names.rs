//! Names for states, strategic regions, victory points and lakes from the geography model
//! (ADR 0063), ported from `src/hoi4_agent_tools/map/gameplay/names.ts`. A feature is named by
//! what the model puts there; names are made unique with compass qualifiers and, as a last
//! resort, numerals. A feature the model gives no name falls back to a counted placeholder.

use std::collections::{BTreeMap, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use serde_json::json;

use super::development::DevelopmentStateInput;
use super::facts::{LAKE, LAND, SEA, center_of};
use super::metrics::ProvinceMetrics;
use super::ports::EconomyNote;
use super::prepare::GameplayBase;
use super::sites::{LocatedSite, land_province_near, site_weight};
use crate::relief::geography::nearest_on_polyline;
use crate::relief::math::js_round;

/// `NameInput`.
pub struct NameInput<'a> {
    pub base: &'a GameplayBase,
    pub metrics: &'a ProvinceMetrics,
    pub sites: &'a [LocatedSite<'a>],
    pub states: &'a [DevelopmentStateInput],
    /// Strategic region number by province index.
    pub region_of: &'a BTreeMap<usize, i64>,
    /// Names already fixed by the caller (reference labels), which win over the model.
    pub fixed_states: &'a HashMap<i64, String>,
    pub fixed_regions: &'a HashMap<i64, String>,
    /// Victory-point provinces by state id, with the value each carries.
    pub victory_points: &'a HashMap<i64, Vec<(usize, i64)>>,
    pub country_names: &'a HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NameCounts {
    pub total: usize,
    pub placeholders: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NameCountSet {
    pub states: NameCounts,
    pub regions: NameCounts,
    pub victory_points: NameCounts,
}

/// `NameResult`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NameResult {
    pub states: BTreeMap<i64, String>,
    pub regions: BTreeMap<i64, String>,
    pub victory: BTreeMap<usize, String>,
    pub lakes: BTreeMap<usize, String>,
    pub counts: NameCountSet,
    pub notes: Vec<EconomyNote>,
}

/// One name to make unique, at a map position.
#[derive(Debug, Clone)]
pub struct NameBase {
    pub key: i64,
    pub name: String,
    pub at: (f64, f64),
}

const ROMAN: [&str; 12] = ["I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII"];

fn roman(position: usize) -> String {
    ROMAN.get(position).map_or_else(|| (position + 1).to_string(), |s| (*s).to_string())
}

/// The compass word for an offset from a group's centre; screen y grows southwards.
fn compass(dx: f64, dy: f64, near: bool) -> &'static str {
    if near {
        return "Central";
    }
    let (ax, ay) = (dx.abs(), dy.abs());
    if ay * 2.414 < ax {
        return if dx > 0.0 { "Eastern" } else { "Western" };
    }
    if ax * 2.414 < ay {
        return if dy > 0.0 { "Southern" } else { "Northern" };
    }
    match (dy > 0.0, dx > 0.0) {
        (true, true) => "Southeastern",
        (true, false) => "Southwestern",
        (false, true) => "Northeastern",
        (false, false) => "Northwestern",
    }
}

/// A name without its leading article, for composing "<name> Shore" and the like.
fn bare(name: &str) -> &str {
    for article in ["the", "a", "an"] {
        if let Some(head) = name.get(..article.len())
            && head.eq_ignore_ascii_case(article)
        {
            let rest = &name[article.len()..];
            let trimmed = rest.trim_start();
            if trimmed.len() < rest.len() {
                return trimmed;
            }
        }
    }
    name
}

/// JavaScript string order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Text(String);

impl Ord for Text {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        compare_code_units(&self.0, &other.0)
    }
}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The key and position of each item that bears one name.
type Members = Vec<(i64, (f64, f64))>;

/// `uniqueNames`: names shared by several items get a compass qualifier by position, then
/// numerals for items still tied. Returns `(key, name)` in the order the TypeScript sets them.
pub fn unique_names(bases: &[NameBase]) -> Vec<(i64, String)> {
    let mut out = Vec::new();
    let mut groups: BTreeMap<Text, Members> = BTreeMap::new();
    for base in bases {
        groups.entry(Text(base.name.clone())).or_default().push((base.key, base.at));
    }
    for (Text(name), members) in groups {
        if let [(key, _)] = members[..] {
            out.push((key, name));
            continue;
        }
        let (mut cx, mut cy) = (0.0, 0.0);
        for &(_, (x, y)) in &members {
            cx += x;
            cy += y;
        }
        cx /= members.len() as f64;
        cy /= members.len() as f64;
        let mut reach: f64 = 0.0;
        for &(_, (x, y)) in &members {
            reach = reach.max((x - cx).abs() + (y - cy).abs());
        }
        let mut by_label: BTreeMap<&'static str, Vec<i64>> = BTreeMap::new();
        for &(key, (x, y)) in &members {
            let (dx, dy) = (x - cx, y - cy);
            let near = members.len() > 2 && dx.abs() + dy.abs() < reach * 0.3;
            let label = if members.len() == 2 {
                let spread_x = (members[0].1.0 - members[1].1.0).abs();
                let spread_y = (members[0].1.1 - members[1].1.1).abs();
                if spread_x >= spread_y {
                    if dx > 0.0 { "Eastern" } else { "Western" }
                } else if dy > 0.0 {
                    "Southern"
                } else {
                    "Northern"
                }
            } else {
                compass(dx, dy, near)
            };
            by_label.entry(label).or_default().push(key);
        }
        for (label, mut keys) in by_label {
            keys.sort_unstable();
            for (position, key) in keys.into_iter().enumerate() {
                let suffix = if position == 0 { String::new() } else { format!(" {}", roman(position)) };
                out.push((key, format!("{label} {name}{suffix}")));
            }
        }
    }
    out
}

fn place_names(base: &GameplayBase) -> HashMap<usize, Vec<String>> {
    let geography = &base.input.geography;
    let (width, height) = (base.input.width as f64, base.input.height as f64);
    let mut out: HashMap<usize, Vec<String>> = HashMap::new();
    let reach = f64::max(8.0, js_round(width * 0.02)) as i64;
    for place in &geography.places {
        let Some(name) = &place.name else { continue };
        let Some((province, _)) = land_province_near(base, place.at.x * width, place.at.y * height, reach) else { continue };
        out.entry(province).or_default().push(name.clone());
    }
    out
}

/// The named river that runs through most of a province's pixels, as an index into `rivers`.
fn river_of_province(base: &GameplayBase) -> Vec<Option<usize>> {
    let geography = &base.input.geography;
    let mut out = vec![None; base.view.count];
    let Some(paths) = &base.input.river_paths else { return out };
    let named: HashMap<&str, usize> = geography.rivers.iter().enumerate().map(|(index, river)| (river.id.as_str(), index)).collect();
    let mut votes: BTreeMap<(usize, usize), u32> = BTreeMap::new();
    for path in paths {
        let Some(&index) = named.get(path.id.as_str()) else { continue };
        if geography.rivers[index].name.is_none() {
            continue;
        }
        for &at in path.pixels.iter().step_by(2) {
            let province = base.view.pixel[at as usize] as usize;
            *votes.entry((province, index)).or_insert(0) += 1;
        }
    }
    let mut best = vec![0u32; base.view.count];
    for ((province, index), count) in votes {
        if count >= 6 && count > best[province] {
            best[province] = count;
            out[province] = Some(index);
        }
    }
    out
}

/// The nearest range with a name within one and a half half-widths of a province's centre.
fn range_of_province(base: &GameplayBase, metrics: &ProvinceMetrics) -> Vec<Option<usize>> {
    let geography = &base.input.geography;
    let provinces = &base.input.provinces;
    let (width, height) = (base.input.width as f64, base.input.height as f64);
    let mut out = vec![None; base.view.count];
    for (id, slot) in out.iter_mut().enumerate() {
        if provinces.kind[id] != LAND || f64::from(metrics.mountain[id]) < 0.2 {
            continue;
        }
        let (x, y) = center_of(&**provinces, id);
        let mut best = f64::INFINITY;
        for (index, range) in geography.ranges.iter().enumerate() {
            if range.name.is_none() {
                continue;
            }
            let near = nearest_on_polyline(&range.path, geography.frame.into(), x / width, y / height);
            let ratio = near.distance / f64::max(near.half_width, 0.002);
            if ratio <= 1.6 && ratio < best {
                best = ratio;
                *slot = Some(index);
            }
        }
    }
    out
}

/// The most frequent name, the first in string order on a tie.
fn most_common(values: &[String]) -> Option<String> {
    let mut counts: BTreeMap<Text, usize> = BTreeMap::new();
    for value in values {
        *counts.entry(Text(value.clone())).or_insert(0) += 1;
    }
    let mut best = None;
    let mut best_count = 0;
    for (Text(value), count) in counts {
        if count > best_count {
            best = Some(value);
            best_count = count;
        }
    }
    best
}

struct Candidate {
    name: String,
    /// Lower ranks win when a state has several.
    rank: f64,
}

/// `nameWorld`.
pub fn name_world(input: &NameInput<'_>) -> NameResult {
    let base = input.base;
    let geography = &base.input.geography;
    let provinces = &base.input.provinces;
    let kind = &provinces.kind;
    let features = &base.features;
    let rivers = river_of_province(base);
    let ranges = range_of_province(base, input.metrics);
    let places = place_names(base);
    let mut site_by_province: HashMap<usize, Vec<&LocatedSite<'_>>> = HashMap::new();
    for located in input.sites {
        if let Some(province) = located.province.filter(|_| located.site.name.is_some()) {
            site_by_province.entry(province).or_default().push(located);
        }
    }
    let country_name =
        |tag: Option<&str>| tag.map_or_else(|| "Free Land".to_string(), |tag| input.country_names.get(tag).cloned().unwrap_or_else(|| tag.to_string()));
    let feature = |list: &[i32], id: usize| usize::try_from(list[id]).ok();
    let lake_name = |id: usize| feature(&features.lake, id).and_then(|lake| geography.lakes[lake].name.clone());
    let mut result = NameResult::default();

    // Lake provinces: the lake's own name.
    for id in 0..base.view.count {
        if kind[id] == LAKE
            && let Some(name) = lake_name(id)
        {
            result.lakes.insert(id, name);
        }
    }

    // States.
    let mut state_bases = Vec::new();
    let mut state_placeholders = 0;
    for state in input.states {
        let mut candidates: Vec<Candidate> = Vec::new();
        let (mut sx, mut sy, mut weight) = (0.0, 0.0, 0.0);
        let (mut lake_votes, mut river_votes, mut range_votes) = (Vec::new(), Vec::new(), Vec::new());
        let (mut place_votes, mut region_votes, mut land_votes) = (Vec::new(), Vec::new(), Vec::new());
        let mut range_provinces = 0;
        for &id in &state.provinces {
            let (x, y) = center_of(&**provinces, id);
            let size = provinces.size[id] as f64;
            sx += x * size;
            sy += y * size;
            weight += size;
            for &other in &provinces.neighbors[id] {
                if kind[other] == LAKE || (kind[other] == SEA && features.lake[other] >= 0) {
                    lake_votes.extend(lake_name(other));
                }
            }
            if let Some(river) = rivers[id] {
                river_votes.extend(geography.rivers[river].name.clone());
            }
            if let Some(range) = ranges[id] {
                range_votes.extend(geography.ranges[range].name.clone());
                range_provinces += 1;
            }
            place_votes.extend(places.get(&id).into_iter().flatten().cloned());
            region_votes.extend(feature(&features.region, id).and_then(|region| geography.regions[region].name.clone()));
            land_votes.extend(feature(&features.land, id).and_then(|land| geography.lands[land].name.clone()));
            for located in site_by_province.get(&id).into_iter().flatten() {
                let site = located.site;
                let strength = site_weight(&site.site_kind) * (1.0 + site.importance);
                let settlement = matches!(site.site_kind.as_str(), "capital" | "city" | "port" | "fortress");
                candidates.push(Candidate {
                    name: site.name.clone().unwrap_or_default(),
                    rank: if settlement { 20.0 - strength } else { 45.0 + (6.0 - strength) / 10.0 },
                });
            }
        }
        let mut add = |name: String, rank: f64| candidates.push(Candidate { name, rank });
        if let Some(lake) = most_common(&lake_votes) {
            add(format!("{} Shore", bare(&lake)), 30.0);
        }
        if river_votes.len() as f64 >= f64::max(2.0, state.provinces.len() as f64 * 0.4)
            && let Some(river) = most_common(&river_votes)
        {
            add(format!("{} Valley", bare(&river)), 40.0);
        }
        if range_provinces * 2 >= state.provinces.len()
            && let Some(range) = most_common(&range_votes)
        {
            add(format!("{} Foothills", bare(&range)), 50.0);
        }
        if let Some(place) = most_common(&place_votes) {
            add(format!("{} Coast", bare(&place)), 60.0);
        }
        if let Some(region) = most_common(&region_votes) {
            add(region, 70.0);
        }
        if let Some(land) = most_common(&land_votes) {
            add(land, 80.0);
        }
        candidates.sort_by(|a, b| a.rank.total_cmp(&b.rank).then_with(|| compare_code_units(&a.name, &b.name)));
        if let Some(fixed) = input.fixed_states.get(&state.id) {
            result.states.insert(state.id, fixed.clone());
            continue;
        }
        match candidates.into_iter().next() {
            None => {
                result.states.insert(state.id, format!("{} District {}", country_name(state.owner.as_deref()), state.id));
                state_placeholders += 1;
            }
            Some(best) => state_bases.push(NameBase { key: state.id, name: best.name, at: (sx / weight, sy / weight) }),
        }
    }
    result.states.extend(unique_names(&state_bases));

    // Strategic regions.
    let mut region_members: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (&id, &region) in input.region_of {
        region_members.entry(region).or_default().push(id);
    }
    let mut region_bases = Vec::new();
    let mut region_placeholders = 0;
    for (&region, members) in &region_members {
        if let Some(fixed) = input.fixed_regions.get(&region) {
            result.regions.insert(region, fixed.clone());
            continue;
        }
        let (mut sx, mut sy, mut weight) = (0.0, 0.0, 0.0);
        let mut weights: BTreeMap<Text, f64> = BTreeMap::new();
        for &id in members {
            let (x, y) = center_of(&**provinces, id);
            let size = provinces.size[id] as f64;
            sx += x * size;
            sy += y * size;
            weight += size;
            let name = if kind[id] == SEA {
                match feature(&features.sea, id) {
                    Some(sea) => geography.seas[sea].name.clone(),
                    None => lake_name(id),
                }
            } else if kind[id] == LAND {
                match feature(&features.region, id) {
                    Some(at) => geography.regions[at].name.clone(),
                    None => feature(&features.land, id).and_then(|land| geography.lands[land].name.clone()),
                }
            } else {
                None
            };
            if let Some(name) = name {
                *weights.entry(Text(name)).or_insert(0.0) += size;
            }
        }
        let mut name = None;
        let mut best = 0.0;
        for (Text(candidate), size) in weights {
            if size > best {
                name = Some(candidate);
                best = size;
            }
        }
        match name {
            None => {
                result.regions.insert(region, format!("Region {region}"));
                region_placeholders += 1;
            }
            Some(name) => region_bases.push(NameBase { key: region, name, at: (sx / weight, sy / weight) }),
        }
    }
    result.regions.extend(unique_names(&region_bases));

    // Victory points: sites by their own name, the rest by what stands around them.
    let mut used_victory = HashSet::new();
    let mut victory_placeholders = 0;
    let mut victory_total = 0;
    let mut pending = Vec::new();
    for state in input.states {
        let Some(points) = input.victory_points.get(&state.id) else { continue };
        let mut ids: Vec<usize> = points.iter().map(|&(id, _)| id).collect();
        ids.sort_unstable();
        for id in ids {
            victory_total += 1;
            let strength = |l: &LocatedSite<'_>| site_weight(&l.site.site_kind) * l.site.importance;
            let named = site_by_province
                .get(&id)
                .and_then(|own| own.iter().min_by(|a, b| strength(b).total_cmp(&strength(a)).then_with(|| compare_code_units(&a.site.id, &b.site.id))));
            let at = center_of(&**provinces, id);
            if let Some(name) = named.and_then(|l| l.site.name.clone()) {
                pending.push(NameBase { key: id as i64, name, at });
                continue;
            }
            let lake_shore = provinces.neighbors[id].iter().find_map(|&other| if kind[other] == LAND { None } else { lake_name(other) });
            let state_name = result.states.get(&state.id).cloned().unwrap_or_default();
            let derived = if let Some(river) = rivers[id] {
                geography.rivers[river].name.as_deref().map(|name| format!("{} Ford", bare(name)))
            } else if let Some(lake) = lake_shore {
                Some(format!("{} Landing", bare(&lake)))
            } else {
                places.get(&id).and_then(|list| list.first().cloned()).or_else(|| (!state_name.contains(" District ")).then(|| format!("{state_name} Town")))
            };
            match derived {
                None => {
                    result.victory.insert(id, format!("{} Settlement {}", country_name(state.owner.as_deref()), id + 1));
                    victory_placeholders += 1;
                }
                Some(name) => pending.push(NameBase { key: id as i64, name, at }),
            }
        }
    }
    for (key, name) in unique_names(&pending) {
        let mut text = name.clone();
        let mut n = 2;
        while used_victory.contains(&text) {
            text = format!("{name} {}", roman(n - 1));
            n += 1;
        }
        used_victory.insert(text.clone());
        result.victory.insert(key as usize, text);
    }

    let counts = NameCountSet {
        states: NameCounts { total: input.states.len(), placeholders: state_placeholders },
        regions: NameCounts { total: region_members.len(), placeholders: region_placeholders },
        victory_points: NameCounts { total: victory_total, placeholders: victory_placeholders },
    };
    result.counts = counts;
    let total = counts.states.total + counts.regions.total + counts.victory_points.total;
    let placeholders = counts.states.placeholders + counts.regions.placeholders + counts.victory_points.placeholders;
    if placeholders > 0 {
        let share = placeholders as f64 / total.max(1) as f64;
        let values = |c: NameCounts| json!({ "total": c.total, "placeholders": c.placeholders });
        result.notes.push(EconomyNote {
            code: "MAP_NAME_PLACEHOLDER",
            severity: "warning",
            message: format!(
                "{placeholders} of {total} states, strategic regions and victory points ({}%) have no name in the geography model and keep a placeholder (\"District N\", \"Region N\", \"Settlement N\"): {} of {} states, {} of {} strategic regions, {} of {} victory points. Name more regions, lands, seas, rivers, lakes or sites in the model",
                crate::validate::appearance::js_to_fixed(share * 100.0, 1),
                counts.states.placeholders,
                counts.states.total,
                counts.regions.placeholders,
                counts.regions.total,
                counts.victory_points.placeholders,
                counts.victory_points.total
            ),
            details: Some(json!({
                "placeholders": placeholders,
                "total": total,
                "share": js_round(share * 1000.0) / 1000.0,
                "states": values(counts.states),
                "regions": values(counts.regions),
                "victoryPoints": values(counts.victory_points),
            })),
        });
    }
    result
}
