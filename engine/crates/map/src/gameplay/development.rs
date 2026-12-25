//! The development model of a geography world (ADR 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/development.ts`: population, state category,
//! infrastructure, factories, resources and victory points follow from the fertility the model
//! states, river access, the coast, passes and the model's sites, not from random rolls.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::facts::{LAKE, LAND, SEA, center_of};
use super::metrics::{ProvinceMetrics, fertility_of};
use super::ports::PortPlan;
use super::prepare::GameplayBase;
use super::sites::{LocatedSite, SITE_VICTORY_POINTS, is_victory_site_kind, site_weight};
use crate::relief::geography::{RangeProfile, nearest_on_polyline};
use crate::relief::math::js_round;

/// A state as the second gameplay stage reads it (`DevelopmentStateInput`, `EconomyState`).
#[derive(Debug, Clone, PartialEq)]
pub struct DevelopmentStateInput {
    pub id: i64,
    pub provinces: Vec<usize>,
    /// Absent for land no workspace country owns (ADR 0069).
    pub owner: Option<String>,
    pub is_capital: bool,
}

/// `DevelopmentOptions`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DevelopmentOptions {
    pub categories: Vec<String>,
    pub slots_for: BTreeMap<String, f64>,
    /// Categories the active game defines, in its order; others fall back to the nearest allowed one.
    pub allowed_categories: Option<Vec<String>>,
    /// Province indices chosen as country capitals.
    pub capital_provinces: HashSet<usize>,
}

/// Amounts by resource name, in the order first given (a TypeScript `Map`).
pub type Resources = Vec<(String, f64)>;

fn add_resource(list: &mut Resources, name: &str, amount: f64) {
    match list.iter_mut().find(|entry| entry.0 == name) {
        Some(entry) => entry.1 += amount,
        None => list.push((name.to_string(), amount)),
    }
}

/// `StateDevelopment`.
#[derive(Debug, Clone, PartialEq)]
pub struct StateDevelopment {
    pub id: i64,
    pub manpower: f64,
    pub category: String,
    pub infrastructure: f64,
    pub civilian: f64,
    pub military: f64,
    pub dockyard: u8,
    pub air_base: u8,
    pub resources: Resources,
    /// `(province, value)` in the order first set.
    pub victory_points: Vec<(usize, i64)>,
    /// 0 to 1: how developed the model says the state is.
    pub development: f64,
    /// Mean fertility of the state's land, 0 to 1.
    pub fertility: f64,
}

/// `DevelopmentResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct DevelopmentResult {
    /// In the order of the input states.
    pub states: Vec<StateDevelopment>,
    /// Provinces that become urban: capitals and every victory point of 8 or more.
    pub urban: BTreeSet<usize>,
    /// Development of every land province, 0 to 1.
    pub province: Vec<f32>,
    pub fertility: Vec<f32>,
}

fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// The ore a range gives, by its profile.
fn range_resource(profile: RangeProfile) -> &'static str {
    match profile {
        RangeProfile::Ridge | RangeProfile::Wall => "steel",
        RangeProfile::Massif => "tungsten",
        RangeProfile::Escarpment => "chromium",
    }
}

fn victory_value(list: &mut Vec<(usize, i64)>, province: usize) -> &mut i64 {
    let at = list.iter().position(|entry| entry.0 == province).unwrap_or_else(|| {
        list.push((province, 0));
        list.len() - 1
    });
    &mut list[at].1
}

/// `developStates`.
pub fn develop_states(
    base: &GameplayBase,
    metrics: &ProvinceMetrics,
    sites: &[LocatedSite<'_>],
    terrain: &BTreeMap<usize, String>,
    states: &[DevelopmentStateInput],
    ports: &PortPlan,
    options: &DevelopmentOptions,
) -> DevelopmentResult {
    let geography = &base.input.geography;
    let provinces = &base.input.provinces;
    let (width, height) = (base.input.width as f64, base.input.height as f64);
    let kind = &provinces.kind;
    let count = base.view.count;
    let mut fertility = vec![0f32; count];
    let mut province = vec![0f32; count];
    // Sites by province.
    let mut site_strength = vec![0f64; count];
    let mut victory_sites: HashMap<usize, i64> = HashMap::new();
    for located in sites {
        let Some(id) = located.province else { continue };
        let site = located.site;
        site_strength[id] = f64::max(site_strength[id], site_weight(&site.site_kind) * (0.4 + (site.importance * 0.6) / 5.0));
        if is_victory_site_kind(&site.site_kind) {
            let index = site.importance - 1.0;
            let points = if index >= 0.0 && index.fract() == 0.0 { SITE_VICTORY_POINTS.get(index as usize).copied() } else { None };
            let entry = victory_sites.entry(id).or_insert(0);
            *entry = (*entry).max(points.unwrap_or(3));
        }
    }
    let gate_province: HashSet<usize> = base.crossings.gates.iter().flat_map(|&(a, b)| [a, b]).collect();
    let beside = |id: usize, wanted: u8| provinces.neighbors[id].iter().any(|&other| kind[other] == wanted);
    for id in 0..count {
        if kind[id] != LAND {
            continue;
        }
        let f = fertility_of(metrics, id, terrain.get(&id).map_or("plains", String::as_str));
        fertility[id] = f as f32;
        let river = clamp01(f64::from(metrics.river_pixels[id]) / f64::max(8.0, 2.0 * f64::sqrt(provinces.size[id] as f64)));
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        province[id] = clamp01(
            0.55 * f
                + 0.12 * river
                + 0.1 * flag(beside(id, SEA))
                + 0.06 * flag(beside(id, LAKE))
                + 0.08 * flag(gate_province.contains(&id))
                + 0.3 * site_strength[id]
                - 0.15 * f64::from(metrics.mountain[id]),
        ) as f32;
    }
    // Ore from the ranges: provinces of mountain terrain near a range crest, richest first.
    let mut resources_of: HashMap<usize, Resources> = HashMap::new();
    for range in &geography.ranges {
        let mut members = Vec::new();
        for id in 0..count {
            if kind[id] != LAND || f64::from(metrics.mountain[id]) < 0.3 {
                continue;
            }
            let (x, y) = center_of(&**provinces, id);
            let near = nearest_on_polyline(&range.path, geography.frame.into(), x / width, y / height);
            if near.distance <= f64::max(near.half_width * 1.5, 0.004) {
                members.push(id);
            }
        }
        if members.is_empty() {
            continue;
        }
        members.sort_by(|&a, &b| metrics.mountain[b].total_cmp(&metrics.mountain[a]).then(a.cmp(&b)));
        let deposits = usize::max(1, members.len().div_ceil(3));
        let mut peak = 0.0;
        for &value in &range.path.peak {
            peak += value;
        }
        peak /= f64::max(1.0, range.path.peak.len() as f64);
        let amount = 2.0 + js_round(6.0 * peak);
        let resource = range_resource(range.profile);
        for &id in members.iter().take(deposits) {
            add_resource(resources_of.entry(id).or_default(), resource, amount);
        }
    }
    // Rubber in the richest jungle.
    let mut jungle: Vec<usize> = terrain.iter().filter(|&(&id, name)| name == "jungle" && kind[id] == LAND).map(|(&id, _)| id).collect();
    jungle.sort_by(|&a, &b| fertility[b].total_cmp(&fertility[a]).then(a.cmp(&b)));
    let richest = (jungle.len() as f64 * 0.4).ceil() as usize;
    for &id in jungle.iter().take(richest) {
        add_resource(resources_of.entry(id).or_default(), "rubber", 1.0 + js_round(4.0 * f64::from(fertility[id])));
    }
    // Mine sites name their resource (steel when they do not).
    for located in sites {
        let Some(id) = located.province else { continue };
        if located.site.site_kind == "mine" {
            add_resource(resources_of.entry(id).or_default(), located.site.resource.as_deref().unwrap_or("steel"), 2.0 + located.site.importance * 3.0);
        }
    }

    let mut result = Vec::with_capacity(states.len());
    let mut urban = BTreeSet::new();
    let categories = &options.categories;
    for state in states {
        let mut pixels = 0.0;
        let mut fertility_sum = 0.0;
        let mut development_sum = 0.0;
        let mut best_site: f64 = 0.0;
        let mut best_province = state.provinces.first().copied().unwrap_or(0);
        for &id in &state.provinces {
            let size = provinces.size[id] as f64;
            pixels += size;
            fertility_sum += f64::from(fertility[id]) * size;
            development_sum += f64::from(province[id]) * size;
            best_site = best_site.max(site_strength[id]);
            if province[id] > province[best_province] || (province[id] == province[best_province] && provinces.size[id] > provinces.size[best_province]) {
                best_province = id;
            }
        }
        let mean_fertility = fertility_sum / pixels;
        let capital_bonus = if state.is_capital { 1.0 } else { 0.0 };
        let development = clamp01(development_sum / pixels + 0.25 * best_site + 0.25 * capital_bonus);
        let barren = mean_fertility < 0.1 && best_site == 0.0 && !state.is_capital;
        let rank = js_round(development * 5.2 + capital_bonus + best_site * 1.5);
        let lowest = if barren { 0.0 } else { 1.0 };
        let capped = f64::min(categories.len() as f64 - 1.0, rank);
        let index = if capped < lowest { lowest } else { capped } as usize;
        let mut category = categories.get(index).cloned().unwrap_or_default();
        if let Some(allowed) = &options.allowed_categories
            && !allowed.contains(&category)
        {
            category =
                if allowed.iter().any(|name| name == "rural") { "rural".to_string() } else { allowed.first().cloned().unwrap_or_else(|| "rural".to_string()) };
        }
        let slots = options.slots_for.get(&category).copied().unwrap_or(2.0);
        let civilian = js_round(slots * (0.25 + 0.3 * development));
        let military = f64::min(slots - civilian, js_round(slots * 0.3 * development));
        let mut resources = Resources::new();
        for id in &state.provinces {
            for (name, amount) in resources_of.get(id).into_iter().flatten() {
                add_resource(&mut resources, name, *amount);
            }
        }
        let mut victory_points = Vec::new();
        for &id in &state.provinces {
            if let Some(&value) = victory_sites.get(&id) {
                *victory_value(&mut victory_points, id) = value;
            }
        }
        for &id in &state.provinces {
            if options.capital_provinces.contains(&id) {
                let value = victory_value(&mut victory_points, id);
                *value = (*value).max(25);
            }
        }
        if victory_points.is_empty() {
            let value = f64::max(1.0, js_round(f64::from(province[best_province]) * 8.0));
            victory_points.push((best_province, value as i64));
        }
        urban.extend(victory_points.iter().filter(|&&(_, value)| value >= 8).map(|&(id, _)| id));
        result.push(StateDevelopment {
            id: state.id,
            manpower: f64::max(1_000.0, js_round((pixels * 180.0 * f64::max(0.08, development)) / 1_000.0) * 1_000.0),
            category,
            infrastructure: js_round(1.0 + development * 3.0 + capital_bonus).clamp(1.0, 5.0),
            civilian,
            military,
            dockyard: u8::from(ports.dockyards.contains(&state.id) && slots - civilian - military > 0.0),
            air_base: if state.is_capital { 2 } else { 0 },
            resources,
            victory_points,
            development,
            fertility: mean_fertility,
        });
    }
    DevelopmentResult { states: result, urban, province, fertility }
}
