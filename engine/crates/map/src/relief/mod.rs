//! Relief and surface synthesis shared by `add_landmass` (T4) and `create_world` (P13b).
//!
//! Ported file for file from `src/hoi4_agent_tools/map/`; each file names its source in its header
//! and in this crate's `PROVENANCE.md`.

pub mod checks;
pub mod classify;
pub mod clusters;
pub mod colour;
pub mod context;
pub mod dds;
pub mod fields;
pub mod full_resolution;
pub mod geography;
pub mod grid;
pub mod hydrology;
pub mod land;
pub mod macro_relief;
pub mod math;
pub mod noise;
pub mod painted;
pub mod provinces;
pub mod river_raster;
pub mod terrain;
pub mod water;
pub mod weather;
