//! The second stage of the geography-driven gameplay layer (ADR 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/economy.ts`: once states, strategic regions and owners
//! exist, plan the ports, the development of every state, the names and the railway cost model,
//! and gather the notes they raise.

use std::collections::{BTreeMap, HashMap};

use serde_json::json;

use super::development::{DevelopmentOptions, DevelopmentResult, DevelopmentStateInput, develop_states};
use super::metrics::{ProvinceMetrics, compute_metrics};
use super::names::{NameInput, NameResult, name_world};
use super::ports::{EconomyNote, HarbourScore, PortPlan, harbour_scores, plan_ports};
use super::prepare::GameplayBase;
use super::rail_cost::{RailCost, build_rail_cost};
use super::sites::{LocatedSite, locate_sites};
use crate::relief::geography::ResolvedSite;

/// `EconomyInput`.
#[derive(Debug, Clone, Default)]
pub struct EconomyInput {
    pub states: Vec<DevelopmentStateInput>,
    /// Province terrain by province index, before victory-point cities turn urban.
    pub terrain: BTreeMap<usize, String>,
    pub options: DevelopmentOptions,
    /// Strategic region number by province index.
    pub region_of: BTreeMap<usize, i64>,
    pub fixed_state_names: HashMap<i64, String>,
    pub fixed_region_names: HashMap<i64, String>,
    pub country_names: HashMap<String, String>,
}

/// A located site that owns its model entry, for the plan.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedSite {
    pub site: ResolvedSite,
    pub province: Option<usize>,
    pub moved: bool,
}

/// `EconomyPlan`.
#[derive(Debug, Clone, PartialEq)]
pub struct EconomyPlan {
    pub metrics: ProvinceMetrics,
    pub sites: Vec<PlacedSite>,
    pub harbours: BTreeMap<usize, HarbourScore>,
    pub ports: PortPlan,
    pub development: DevelopmentResult,
    pub names: NameResult,
    pub rail_cost: RailCost,
    /// Land forts by province index, from the passes with a fort level.
    pub forts: BTreeMap<usize, f64>,
    pub notes: Vec<EconomyNote>,
}

/// `planEconomy`.
pub fn plan_economy(base: &GameplayBase, input: &EconomyInput) -> EconomyPlan {
    let metrics = compute_metrics(&base.input, &base.view);
    let sites: Vec<LocatedSite<'_>> = locate_sites(base);
    let harbours = harbour_scores(base, &metrics, &sites);
    let ports = plan_ports(base, &harbours, &sites, &input.states);
    let development = develop_states(base, &metrics, &sites, &input.terrain, &input.states, &ports, &input.options);
    let victory_points: HashMap<i64, Vec<(usize, i64)>> = development.states.iter().map(|state| (state.id, state.victory_points.clone())).collect();
    let names = name_world(&NameInput {
        base,
        metrics: &metrics,
        sites: &sites,
        states: &input.states,
        region_of: &input.region_of,
        fixed_states: &input.fixed_state_names,
        fixed_regions: &input.fixed_region_names,
        victory_points: &victory_points,
        country_names: &input.country_names,
    });
    let mut terrain = input.terrain.clone();
    for &id in &development.urban {
        terrain.insert(id, "urban".to_string());
    }
    let mut trunk: Vec<i64> = Vec::new();
    for state in &development.states {
        for &(province, value) in &state.victory_points {
            let id = province as i64 + 1;
            if value >= 8 && !trunk.contains(&id) {
                trunk.push(id);
            }
        }
    }
    let rail_cost = build_rail_cost(base, &metrics, terrain, trunk);
    let mut forts: BTreeMap<usize, f64> = BTreeMap::new();
    for fort in &base.crossings.forts {
        let level = forts.entry(fort.province).or_insert(0.0);
        *level = level.max(fort.level);
    }
    let mut notes: Vec<EconomyNote> = ports.notes.iter().chain(&names.notes).cloned().collect();
    let water_sites = sites.iter().filter(|located| located.province.is_none() && !located.site.on_water).count();
    if water_sites > 0 {
        notes.push(EconomyNote {
            code: "MAP_SITE_UNPLACED",
            severity: "warning",
            message: format!(
                "{water_sites} site(s) of the model lie farther than a few pixels from any land province, so they name nothing and give no victory point"
            ),
            details: Some(json!({ "sites": water_sites })),
        });
    }
    let named_states = names.counts.states.total - names.counts.states.placeholders;
    let named_regions = names.counts.regions.total - names.counts.regions.placeholders;
    notes.push(EconomyNote {
        code: "MAP_DEVELOPMENT_PLANNED",
        severity: "info",
        message: format!(
            "Planned {} port(s), {} state economies, {named_states} of {} state names and {} crossing(s) from the geography model",
            ports.ports.len(),
            development.states.len(),
            names.counts.states.total,
            base.crossings.summary.straits + base.crossings.summary.canals
        ),
        details: Some(json!({
            "ports": ports.ports.len(),
            "states": development.states.len(),
            "namedStates": named_states,
            "namedRegions": named_regions,
            "sites": sites.len(),
        })),
    });
    let sites = sites.iter().map(|l| PlacedSite { site: l.site.clone(), province: l.province, moved: l.moved }).collect();
    EconomyPlan { metrics, sites, harbours, ports, development, names, rail_cost, forts, notes }
}
