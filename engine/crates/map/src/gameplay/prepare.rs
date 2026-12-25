//! The geography-driven gameplay layer of a generated world (ADR 0062, 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/prepare.ts`: the first stage reads the finished province
//! raster, derives the shared facts and plans the adjacency rows and rules. The second stage
//! (ports, development, names, railways) runs once states and ownership exist.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::crossings::{CrossingInput, CrossingNote, CrossingPlan, plan_crossings};
use super::facts::{BorderTable, ProvinceFeatures, ProvinceRasterView, build_border_table, province_features, province_view_of};
use super::geo::{GameplayGeography, WorldProvinces};
use crate::model::MapError;
use crate::relief::fields::TerrainFields;

/// Pixel path of a river, for naming the land it runs through.
#[derive(Debug, Clone)]
pub struct RiverPath {
    pub id: String,
    pub pixels: Vec<i32>,
}

/// `PrepareInput`.
#[derive(Clone)]
pub struct PrepareInput {
    pub width: usize,
    pub height: usize,
    pub geography: Arc<GameplayGeography>,
    pub provinces: Arc<WorldProvinces>,
    /// `heightmap.bmp` values.
    pub heights: Arc<[u8]>,
    /// `rivers.bmp` indices.
    pub river_bitmap: Arc<[u8]>,
    pub fields: Option<Arc<TerrainFields>>,
    /// Pixel paths of the rivers, for naming the land they run through.
    pub river_paths: Option<Vec<RiverPath>>,
    /// `autoStraits.maxGapPx`; `None` adds no automatic strait.
    pub auto_straits_max_gap_px: Option<f64>,
    /// Indices of `geography.lakes` that were written as inland seas.
    pub inland_seas: Vec<usize>,
    pub impassable_limit: Option<usize>,
    /// The `AbortSignal`: set to stop the planner (`MAP_OPERATION_ABORTED`).
    pub signal: Option<Arc<AtomicBool>>,
}

/// `GameplayBase`.
pub struct GameplayBase {
    pub input: PrepareInput,
    pub view: ProvinceRasterView,
    pub features: ProvinceFeatures,
    pub borders: BorderTable,
    pub crossings: CrossingPlan,
    pub notes: Vec<CrossingNote>,
}

/// `prepareGameplay`.
pub fn prepare_gameplay(input: PrepareInput) -> Result<GameplayBase, MapError> {
    let view = province_view_of(&input.provinces, input.width, input.height);
    let features = province_features(&input.geography, &view, &input.provinces.kind);
    let borders = build_border_table(&view, &input.heights, &input.river_bitmap);
    let crossings = plan_crossings(&CrossingInput {
        width: input.width,
        height: input.height,
        geography: &input.geography,
        view: &view,
        kind: &input.provinces.kind,
        neighbors: &input.provinces.neighbors,
        center: &*input.provinces,
        features: &features,
        borders: &borders,
        auto_straits_max_gap_px: input.auto_straits_max_gap_px,
        inland_seas: &input.inland_seas,
        impassable_limit: input.impassable_limit,
        signal: input.signal.as_deref(),
    })?;
    let notes = crossings.notes.clone();
    Ok(GameplayBase { input, view, features, borders, crossings, notes })
}
