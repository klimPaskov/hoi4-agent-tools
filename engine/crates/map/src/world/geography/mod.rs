//! The geography model of `geography/` (ADR 0056): the resolved model, its geometry and raster
//! helpers, resolution from a request, preparation and previews.
//!
//! The resolved types and the geometry and raster helpers live in [`crate::relief::geography`]
//! (ported first, for relief) and are re-exported here under their TS-faithful snake_case names, so
//! callers name `world::geography::ResolvedGeography`, `RasterGrid`, `scan_area_strip` and so on.

// `preview.rs` is not declared: the overlay and report of `preview.ts` are only half written and
// only `create_world` needs them.
pub mod preparation;
pub mod resolve;
pub mod schema;

pub use crate::relief::geography::*;
pub use crate::relief::provinces::WorldProvinces;
