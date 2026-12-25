//! The geography-driven gameplay layer of a generated world (ADR 0062, 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/`.
//!
//! `crossing-validation.ts` is ported in [`crate::validate::crossing`]. The inputs the layer
//! reads (the resolved model and the province raster) are named in [`geo`].

// Province ids index several parallel arrays, which reads better than zips.
#![allow(clippy::needless_range_loop)]

pub mod crossings;
pub mod development;
pub mod economy;
pub mod facts;
pub mod geo;
pub mod inland_sea;
pub mod metrics;
pub mod names;
pub mod ports;
pub mod prepare;
pub mod rail_cost;
pub mod reachability;
pub mod sites;
