//! Relief and surface synthesis shared by `add_landmass` (T4) and `create_world` (P13b).
//!
//! Ported file for file from `src/hoi4_agent_tools/map/`; each file names its source in its header
//! and in this crate's `PROVENANCE.md`.

pub mod geography;
pub mod noise;
pub mod math;
pub mod grid;
pub mod fields;
pub mod land;
pub mod checks;
pub mod full_resolution;
pub mod water;
pub mod macro_relief;
pub mod painted;
pub mod hydrology;
pub mod river_raster;
pub mod terrain;
pub mod provinces;
pub mod classify;
pub mod colour;
pub mod weather;
pub mod dds;
pub mod context;
pub mod clusters;
