//! The cost of laying a railway between two neighbouring provinces (ADR 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/rail-cost.ts`: distance between the province centres, the
//! ground, the climb across the border, a river on the border, and a model road, which makes the
//! way easier.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::facts::{BorderTable, LAND, center_of, distance_on_map, pair_key};
use super::geo::{GameplayGeography, WorldProvinces};
use super::metrics::ProvinceMetrics;
use super::prepare::GameplayBase;
use crate::relief::geography::nearest_on_polyline;
use crate::supply::RailCostModel;

/// Height units of climb that cost one step of plain ground.
const CLIMB_PER_STEP: f64 = 12.0;
const RIVER_CROSSING_COST: f64 = 1.1;
const GATE_DISCOUNT: f64 = 0.7;
const ROAD_DISCOUNT: [f64; 4] = [1.0, 0.85, 0.72, 0.6];

/// `RAIL_TERRAIN_FACTOR`: cost per unit of distance by the ground of the province entered.
pub fn rail_terrain_factor(terrain: &str) -> f64 {
    match terrain {
        "urban" => 0.8,
        "desert" => 1.3,
        "forest" => 1.25,
        "hills" => 1.6,
        "jungle" => 2.0,
        "marsh" => 2.2,
        "mountain" => 3.0,
        _ => 1.0,
    }
}

/// The railway costs of one world, computed as the planner asks and kept.
#[derive(Debug, Clone, PartialEq)]
pub struct RailCost {
    geography: Arc<GameplayGeography>,
    provinces: Arc<WorldProvinces>,
    borders: BorderTable,
    mean_height: Vec<f32>,
    terrain: BTreeMap<usize, String>,
    trunk: Vec<i64>,
    gates: HashSet<usize>,
    width: f64,
    height: f64,
    spacing: f64,
    cache: RefCell<HashMap<usize, f64>>,
}

/// `buildRailCost`. `trunk` holds the province ids (1-based) trunk lines must reach.
pub fn build_rail_cost(base: &GameplayBase, metrics: &ProvinceMetrics, terrain: BTreeMap<usize, String>, trunk: Vec<i64>) -> RailCost {
    let provinces = &base.input.provinces;
    let count = base.view.count;
    let mut land_pixels = 0.0;
    let mut land_count = 0.0;
    for id in 0..count {
        if provinces.kind[id] == LAND {
            land_pixels += provinces.size[id] as f64;
            land_count += 1.0;
        }
    }
    RailCost {
        geography: Arc::clone(&base.input.geography),
        provinces: Arc::clone(provinces),
        borders: base.borders.clone(),
        mean_height: metrics.mean_height.clone(),
        terrain,
        trunk,
        gates: base.crossings.gates.iter().map(|&(a, b)| pair_key(a, b, count)).collect(),
        width: base.input.width as f64,
        height: base.input.height as f64,
        spacing: f64::max(8.0, f64::sqrt(land_pixels / f64::max(1.0, land_count))),
        cache: RefCell::new(HashMap::new()),
    }
}

impl RailCost {
    fn edge(&self, a: usize, b: usize) -> f64 {
        let key = pair_key(a, b, self.provinces.kind.len());
        if let Some(&known) = self.cache.borrow().get(&key) {
            return known;
        }
        let (ax, ay) = center_of(&*self.provinces, a);
        let (bx, by) = center_of(&*self.provinces, b);
        let distance = distance_on_map(ax, ay, bx, by, self.width) / self.spacing;
        let factor = |id: usize| rail_terrain_factor(self.terrain.get(&id).map_or("plains", String::as_str));
        let mut cost = distance * f64::max(factor(a), factor(b));
        let ha = f64::from(self.mean_height[a]);
        let hb = f64::from(self.mean_height[b]);
        cost += (ha - hb).abs() / CLIMB_PER_STEP;
        if let Some(stat) = self.borders.get(key).filter(|stat| stat.count > 0.0) {
            let crest = stat.top / stat.count;
            cost += f64::max(0.0, crest - f64::max(ha, hb)) / CLIMB_PER_STEP;
            cost += RIVER_CROSSING_COST * f64::min(1.0, (stat.rivers / stat.count) * 2.0);
            if self.gates.contains(&key) {
                cost *= GATE_DISCOUNT;
            }
            for road in &self.geography.roads {
                let near =
                    nearest_on_polyline(&road.path, self.geography.frame.into(), stat.sum_x / stat.count / self.width, stat.sum_y / stat.count / self.height);
                if near.distance <= f64::max(0.004, (1.5 * self.spacing) / self.width) {
                    let level = road.importance.min(3.0);
                    cost *= if level.fract() == 0.0 && level >= 0.0 { ROAD_DISCOUNT[level as usize] } else { 0.85 };
                    break;
                }
            }
        }
        let result = f64::max(0.2, cost);
        self.cache.borrow_mut().insert(key, result);
        result
    }
}

impl RailCostModel for RailCost {
    fn cost(&self, from: i64, to: i64) -> f64 {
        // Province ids are 1-based.
        self.edge((from - 1) as usize, (to - 1) as usize)
    }

    fn trunk(&self) -> &[i64] {
        &self.trunk
    }
}
