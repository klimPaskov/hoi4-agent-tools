//! The geography-driven gameplay layer of a generated world (ADR 0062, 0063), ported from
//! `src/hoi4_agent_tools/map/gameplay/`. Packet at5-map-refs.
//!
//! `crossing-validation.ts` is ported in [`crate::validate::crossing`]. The inputs the layer
//! reads (the straits, sites, roads and places of the resolved model, and the province raster)
//! are in [`geo`].

pub mod facts;
pub mod geo;
