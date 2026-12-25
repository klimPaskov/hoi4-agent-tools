//! Decision analyzer (packet P7).
//!
//! Ported from `src/hoi4_agent_tools/decision/` (`source-inventory.ts`, `evaluation.ts`,
//! `cost.ts`, `lifecycle.ts`, `comparison.ts` and the read side of `service.ts`) and
//! `src/hoi4_agent_tools/reference/suggestions.ts`; each adapted file names its source in its
//! header and in this crate's `PROVENANCE.md`. The AI weight analysis (`ai.ts`), the report
//! artifact and the writers stay out of this crate. The pure entry point is [`inspect`]; the
//! engine operation that calls it is registered by the integrator.

mod cost;
mod index;
mod inventory;
mod lifecycle;
mod ops;
mod refusal;
mod service;
mod shim;
mod snapshot;
mod suggestions;

pub mod comparison;
pub mod evaluation;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

pub use cost::{CostInspection, CostKind, PaymentEffect, inspect_decision_cost};
pub use inventory::{
    CategorySource, DecisionKind, DecisionSource, Field, Fields, Inventory, OverrideRecord, SnapshotFacts, SourceBase, TargetCatalog, UnresolvedDefinition,
    decision_target_catalog,
};
pub use lifecycle::{Duration, LifecycleInspection, inspect_decision_lifecycle};
pub use refusal::Refusal;
pub use service::{InspectOutput, InspectRequest, Mode, SnapshotInput, UnresolvedSample, condition_scenario, inspect, inspect_with};
pub use snapshot::Snapshot;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    ops::register(registry);
}
