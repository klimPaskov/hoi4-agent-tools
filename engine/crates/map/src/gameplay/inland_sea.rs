//! Inland seas (ADR 0062), ported from `src/hoi4_agent_tools/map/gameplay/inland-sea.ts`: a model
//! lake with `gameplay: 'inland-sea'` is navigable water with ports on its shore, so its water
//! body is written as sea. Small lakes stay lakes.

use std::collections::{BTreeMap, HashMap};

use super::facts::{LAKE, SEA, fact_grid, paint_areas};
use crate::relief::geography::{LakeGameplay, ResolvedArea, ResolvedGeography};
use crate::relief::grid::label_components;

/// `InlandSeaConversion`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InlandSeaConversion {
    /// Indices into `geography.lakes` that became sea, with the pixels converted.
    pub converted: Vec<(usize, usize)>,
    /// Inland-sea lakes that left no water body to convert (drawn under land or too small).
    pub missing: Vec<usize>,
}

/// `convertInlandSeas`: `kind` is modified in place, and `elevation` to the sea value the province
/// generator expects.
pub fn convert_inland_seas(kind: &mut [u8], elevation: &mut [f32], width: usize, height: usize, geography: &ResolvedGeography) -> InlandSeaConversion {
    let wanted: Vec<(usize, &ResolvedArea)> = geography
        .lakes
        .iter()
        .enumerate()
        .filter(|(_, lake)| lake.gameplay == LakeGameplay::InlandSea)
        .map(|(position, lake)| (position, &lake.area))
        .collect();
    if wanted.is_empty() {
        return InlandSeaConversion::default();
    }
    let grid = fact_grid(width, height);
    let areas: Vec<&ResolvedArea> = wanted.iter().map(|&(_, area)| area).collect();
    let painted = paint_areas(&areas, grid);
    let components = label_components(width, height, |index| kind[index] == LAKE);
    let mut votes: BTreeMap<u64, u64> = BTreeMap::new();
    let mut total: HashMap<u64, u64> = HashMap::new();
    for y in (0..height).step_by(2) {
        let gy = usize::min(grid.height - 1, (((y as f64 + 0.5) * grid.height as f64) / height as f64).floor() as usize);
        for x in (0..width).step_by(2) {
            let Ok(label) = u64::try_from(components.label[y * width + x]) else { continue };
            // A body belongs to the lake with most of its samples; it must be mostly inside it.
            *total.entry(label).or_insert(0) += 1;
            let gx = usize::min(grid.width - 1, (((x as f64 + 0.5) * grid.width as f64) / width as f64).floor() as usize);
            let value = painted[gy * grid.width + gx];
            if value == 0 {
                continue;
            }
            *votes.entry(label * 4_096 + u64::from(value - 1)).or_insert(0) += 1;
        }
    }
    let mut owner: HashMap<u64, u64> = HashMap::new();
    for (&key, &count) in &votes {
        let label = key / 4_096;
        let lake = key - label * 4_096;
        if count * 2 < total.get(&label).copied().unwrap_or(0) {
            continue;
        }
        let best = owner.get(&label).map_or(0, |best| votes.get(&(label * 4_096 + best)).copied().unwrap_or(0));
        if count > best {
            owner.insert(label, lake);
        }
    }
    let mut pixels_of: BTreeMap<usize, usize> = BTreeMap::new();
    for (index, cell) in kind.iter_mut().enumerate() {
        let Ok(label) = u64::try_from(components.label[index]) else { continue };
        let Some(&lake) = owner.get(&label) else { continue };
        *cell = SEA;
        elevation[index] = -0.15;
        *pixels_of.entry(lake as usize).or_insert(0) += 1;
    }
    let converted = pixels_of.iter().map(|(&lake, &pixels)| (wanted[lake].0, pixels)).collect();
    let missing = wanted.iter().enumerate().filter(|(position, _)| !pixels_of.contains_key(position)).map(|(_, &(position, _))| position).collect();
    InlandSeaConversion { converted, missing }
}
