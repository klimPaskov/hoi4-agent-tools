//! The world of `create_world`: geography resolution and preparation, the feature-aware
//! partition, the world edge, drainage, realms and the world generator (packet at5-map-world).
//!
//! Ported from `src/hoi4_agent_tools/map/world*.ts`, `partition*.ts` and `geography/`. The relief
//! and hydrology stages stay in [`crate::relief`] and [`crate::landmass`]; this module reuses them.
//!
//! Module paths mirror the TS files: `world-edge.ts` is [`edge`], `world-drainage.ts` is
//! [`drainage`], `world-realms.ts` is [`realms`], `world-partition.ts` is [`partition_spec`],
//! `world-outputs.ts` is [`outputs`], `world-preview.ts` is [`preview`], `world-preview-style.ts`
//! is [`preview_style`], `partition*.ts` is [`partition`], `geography/` is [`geography`], and
//! `world.ts` is [`spec`] (its types) and [`generate`] (its code).

pub mod drainage;
pub mod edge;
pub mod external_stub;
pub mod generate;
pub mod geography;
pub mod outputs;
pub mod partition;
pub mod partition_spec;
pub mod preview;
pub mod preview_style;
pub mod realms;
pub mod spec;

/// Provinces of a generated world (`WorldProvinces` of `world-provinces.ts`).
pub use crate::relief::provinces::WorldProvinces;
