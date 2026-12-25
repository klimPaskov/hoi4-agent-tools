//! Ports and naval bases from the shape of the coast (ADR 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/ports.ts`. Every coastal province gets a harbour score from
//! how sheltered its coast is, river mouths, the depth class of the sea it faces, the length of
//! its coast and the port and city sites of the model.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::development::DevelopmentStateInput;
use super::facts::{BorderStat, LAND, SEA, center_of, distance_on_map, pair_key};
use super::metrics::ProvinceMetrics;
use super::prepare::GameplayBase;
use super::sites::{LocatedSite, site_weight};
use crate::relief::geography::LakeGameplay;
use crate::relief::math::js_round;

/// The share of coastal states that get a port by score alone; port sites and capitals add more.
pub const PORT_STATE_SHARE: f64 = 0.45;

/// `HarbourScore`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HarbourScore {
    pub province: usize,
    /// The sea province the port faces: the one with the longest shared coast.
    pub sea: usize,
    pub score: f64,
    pub concavity: f64,
    pub shelter: f64,
    pub mouth: f64,
    pub depth: f64,
    pub sites: f64,
    pub coast: f64,
}

/// Why a province got its port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortReason {
    Score,
    Site,
    Capital,
    CoastFloor,
}

/// `PortAssignment`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PortAssignment {
    pub province: usize,
    pub level: f64,
    pub score: f64,
    pub reason: PortReason,
}

/// A note of the second gameplay stage.
#[derive(Debug, Clone, PartialEq)]
pub struct EconomyNote {
    pub code: &'static str,
    /// `warning` or `info`.
    pub severity: &'static str,
    pub message: String,
    pub details: Option<Value>,
}

/// `PortPlan`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PortPlan {
    /// Port level by province index.
    pub ports: BTreeMap<usize, PortAssignment>,
    /// States that also get a dockyard.
    pub dockyards: HashSet<i64>,
    pub notes: Vec<EconomyNote>,
}

fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

fn depth_score(class: &str) -> f64 {
    match class {
        "shelf" => 1.0,
        "abyss" => 0.3,
        _ => 0.6,
    }
}

/// Share of non-land samples in the disc of `radius` pixels around a point.
fn water_share(base: &GameplayBase, cx: f64, cy: f64, radius: i64) -> f64 {
    let (width, height) = (base.input.width as i64, base.input.height as i64);
    let kind = &base.input.provinces.kind;
    let step = i64::max(1, js_round(radius as f64 / 7.0) as i64) as usize;
    let mut water = 0u32;
    let mut total = 0u32;
    for dy in (-radius..=radius).step_by(step) {
        for dx in (-radius..=radius).step_by(step) {
            if dx * dx + dy * dy > radius * radius {
                continue;
            }
            let y = js_round(cy + dy as f64) as i64;
            if !(0..height).contains(&y) {
                continue;
            }
            let x = ((js_round(cx + dx as f64) as i64 % width) + width) % width;
            total += 1;
            if kind[base.view.pixel[(y * width + x) as usize] as usize] != LAND {
                water += 1;
            }
        }
    }
    if total == 0 { 0.5 } else { f64::from(water) / f64::from(total) }
}

/// `harbourScores`, by province index.
pub fn harbour_scores(base: &GameplayBase, metrics: &ProvinceMetrics, sites: &[LocatedSite<'_>]) -> BTreeMap<usize, HarbourScore> {
    let width = base.input.width as f64;
    let geography = &base.input.geography;
    let provinces = &base.input.provinces;
    let kind = &provinces.kind;
    let count = base.view.count;
    let small = f64::max(5.0, js_round(0.006 * width)) as i64;
    let large = f64::max(14.0, js_round(0.02 * width)) as i64;
    // Site strength near each province: in the province itself, or one province away.
    let mut site_here = vec![0f64; count];
    for located in sites {
        let Some(province) = located.province else { continue };
        let site = located.site;
        let weight = match site.site_kind.as_str() {
            "port" => 1.0,
            "capital" | "city" => 0.5,
            other => site_weight(other) * 0.3,
        };
        site_here[province] = f64::max(site_here[province], weight * (0.5 + site.importance / 10.0));
    }
    let coast_of = |id: usize, other: usize| base.borders.get(pair_key(id, other, count));
    let mut out = BTreeMap::new();
    for id in 0..count {
        if kind[id] != LAND {
            continue;
        }
        let mut coast = 0.0;
        let mut best: Option<(usize, BorderStat)> = None;
        let mut sorted = provinces.neighbors[id].clone();
        sorted.sort_unstable();
        for other in sorted {
            if kind[other] != SEA {
                continue;
            }
            if let Some(candidate) = coast_of(id, other).filter(|c| c.count > coast) {
                coast = candidate.count;
                best = Some((other, *candidate));
            }
        }
        let Some((sea, stat)) = best else { continue };
        let mut total_coast = 0.0;
        for &other in &provinces.neighbors[id] {
            if kind[other] == SEA {
                total_coast += coast_of(id, other).map_or(0.0, |s| s.count);
            }
        }
        let cx = stat.sum_x / stat.count;
        let cy = stat.sum_y / stat.count;
        let concavity = clamp01((0.58 - water_share(base, cx, cy, small)) / 0.3);
        let shelter = clamp01((0.6 - water_share(base, cx, cy, large)) / 0.35);
        let mouth = clamp01(f64::from(metrics.mouth_width[id]) / 11.0);
        let sea_feature = usize::try_from(base.features.sea[sea]).ok();
        let lake_feature = usize::try_from(base.features.lake[sea]).ok();
        let depth_class = match (sea_feature, lake_feature) {
            (None, Some(lake)) => geography.lakes[lake].depth_class.as_str(),
            (Some(feature), _) => geography.seas[feature].depth_class.as_str(),
            (None, None) => "open",
        };
        let depth = depth_score(depth_class);
        let mut near = site_here[id];
        for &other in &provinces.neighbors[id] {
            if kind[other] == LAND {
                near = near.max(site_here[other] * 0.6);
            }
        }
        let contact = clamp01(total_coast / f64::max(6.0, 2.0 * f64::sqrt(provinces.size[id] as f64)));
        let score = clamp01(0.28 * concavity + 0.2 * shelter + 0.14 * mouth + 0.1 * depth + 0.18 * near + 0.1 * contact);
        out.insert(id, HarbourScore { province: id, sea, score, concavity, shelter, mouth, depth, sites: near, coast: total_coast });
    }
    out
}

fn assign(plan: &mut PortPlan, state: &DevelopmentStateInput, score: HarbourScore, reason: PortReason, importance: f64) {
    let capital = if state.is_capital { 1.0 } else { 0.0 };
    let level = (1.0 + js_round(3.0 * score.score) + f64::max(0.0, importance - 2.0) + capital).clamp(1.0, 6.0);
    if plan.ports.get(&score.province).is_some_and(|previous| previous.level >= level) {
        return;
    }
    plan.ports.insert(score.province, PortAssignment { province: score.province, level, score: score.score, reason });
    if level >= 3.0 || state.is_capital {
        plan.dockyards.insert(state.id);
    }
}

/// `planPorts`.
pub fn plan_ports(base: &GameplayBase, scores: &BTreeMap<usize, HarbourScore>, sites: &[LocatedSite<'_>], states: &[DevelopmentStateInput]) -> PortPlan {
    let provinces = &base.input.provinces;
    let geography = &base.input.geography;
    let kind = &provinces.kind;
    let width = base.input.width as f64;
    let mut plan = PortPlan::default();
    let mut state_of_province: HashMap<usize, usize> = HashMap::new();
    for (position, state) in states.iter().enumerate() {
        for &id in &state.provinces {
            state_of_province.insert(id, position);
        }
    }
    // Port sites name their province directly; one outside the coast cannot hold a port.
    let mut port_site_of: HashMap<usize, f64> = HashMap::new();
    for located in sites {
        let site = located.site;
        let Some(province) = located.province.filter(|_| site.site_kind == "port") else { continue };
        if let Some(lake) = site.lake_id.as_deref().and_then(|id| geography.get_lake(id))
            && lake.gameplay != LakeGameplay::InlandSea
        {
            plan.notes.push(EconomyNote {
                code: "MAP_PORT_LAKE_UNSUPPORTED",
                severity: "warning",
                message: format!(
                    "Port {} stands on lake {}, which is a decorative lake: the engine gives a lake province no fleet and no naval base. Set the lake's gameplay to \"inland-sea\" to give it ports, or make the site a city",
                    site.id, lake.id
                ),
                details: Some(json!({ "siteId": site.id, "lakeId": lake.id })),
            });
            continue;
        }
        // A site on the shore may fall in a province just inland; the nearest harbour within a few
        // percent of the map width then holds the port.
        let mut target = province;
        if !scores.contains_key(&target) {
            let x = site.at.x * width;
            let y = site.at.y * base.input.height as f64;
            let mut nearest = 0.03 * width;
            for &candidate in scores.keys() {
                let (cx, cy) = center_of(&**provinces, candidate);
                let d = distance_on_map(cx, cy, x, y, width);
                if d < nearest {
                    nearest = d;
                    target = candidate;
                }
            }
        }
        if !scores.contains_key(&target) {
            plan.notes.push(EconomyNote {
                code: "MAP_PORT_SITE_NOT_COASTAL",
                severity: "warning",
                message: format!("Port site {} falls in an inland province ({}); no naval base was placed. Move the site to the coast", site.id, province + 1),
                details: Some(json!({ "siteId": site.id, "province": province + 1 })),
            });
            continue;
        }
        let entry = port_site_of.entry(target).or_insert(0.0);
        *entry = entry.max(site.importance);
    }
    // States ranked by their best harbour.
    let best: Vec<Option<HarbourScore>> = states
        .iter()
        .map(|state| {
            let mut top: Option<HarbourScore> = None;
            for id in &state.provinces {
                let Some(&score) = scores.get(id) else { continue };
                if top.is_none_or(|top| score.score > top.score || (score.score == top.score && *id < top.province)) {
                    top = Some(score);
                }
            }
            top
        })
        .collect();
    let mut ranked: Vec<f64> = best.iter().flatten().map(|score| score.score).collect();
    ranked.sort_by(|a, b| b.total_cmp(a));
    let cutoff = if ranked.is_empty() { 1.0 } else { ranked[usize::min(ranked.len() - 1, (PORT_STATE_SHARE * ranked.len() as f64).floor() as usize)] };
    for (position, state) in states.iter().enumerate() {
        let mut sited: Vec<usize> = state.provinces.iter().copied().filter(|id| port_site_of.contains_key(id)).collect();
        sited.sort_by(|a, b| port_site_of[b].total_cmp(&port_site_of[a]).then(a.cmp(b)));
        for id in &sited {
            if let Some(&score) = scores.get(id) {
                assign(&mut plan, state, score, PortReason::Site, port_site_of[id]);
            }
        }
        let Some(top) = best[position].filter(|_| sited.is_empty()) else { continue };
        if state.is_capital {
            assign(&mut plan, state, top, PortReason::Capital, 0.0);
        } else if top.score >= cutoff && top.score > 0.25 {
            assign(&mut plan, state, top, PortReason::Score, 0.0);
        }
    }
    // Every coastal territory of a country keeps at least one port.
    let mut seen: HashSet<usize> = HashSet::new();
    let owner_of = |id: usize| state_of_province.get(&id).map(|&at| states[at].owner.as_deref());
    for state in states {
        for &start in &state.provinces {
            if seen.contains(&start) || kind[start] != LAND {
                continue;
            }
            let mut queue = vec![start];
            seen.insert(start);
            let mut has_port = false;
            let mut top: Option<HarbourScore> = None;
            let mut head = 0;
            while head < queue.len() {
                let id = queue[head];
                head += 1;
                has_port |= plan.ports.contains_key(&id);
                if let Some(&score) = scores.get(&id)
                    && top.is_none_or(|top| score.score > top.score)
                {
                    top = Some(score);
                }
                for &next in &provinces.neighbors[id] {
                    // A province outside every state has no owner, as ownerless land has none.
                    if !seen.contains(&next) && kind[next] == LAND && owner_of(next).flatten() == state.owner.as_deref() {
                        seen.insert(next);
                        queue.push(next);
                    }
                }
            }
            if let Some(top) = top.filter(|_| !has_port)
                && let Some(&at) = state_of_province.get(&top.province)
            {
                assign(&mut plan, &states[at], top, PortReason::CoastFloor, 0.0);
            }
        }
    }
    plan
}
