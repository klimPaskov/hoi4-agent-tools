//! TEMPORARY stub of types owned by packet at5-map-refs and agent C1 (`partition_spec.rs`), so
//! `world::spec` compiles before they land. Remove this file and its `pub mod` line in
//! `world/mod.rs` once the real modules exist, and switch the `external` use-block of
//! `world/spec.rs` to the real paths named in its comments.

/// Stand-in for `gameplay::crossings::CrossingPlan`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CrossingPlan;

/// Stand-in for `gameplay::economy::EconomyPlan`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EconomyPlan;

/// Stand-in for `references::reference_world::ReferenceWorldRaster`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReferenceWorldRaster;

/// Stand-in for `world::partition_spec::WorldPartitionSpec`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldPartitionSpec;
