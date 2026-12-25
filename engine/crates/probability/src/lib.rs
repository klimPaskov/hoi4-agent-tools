//! Probability and timing analysis (packet P7).
//!
//! Ported from `src/hoi4_agent_tools/probability/` and the condition evaluator of
//! `src/hoi4_agent_tools/core/`; each adapted file names its source in its header and in this
//! crate's `PROVENANCE.md`. The TypeScript service keeps workspace scanning, result assembly,
//! rendering and artifacts, and calls the operations registered here (ADR 0089).

pub use hoi4_conditions::{condition, corpus, definitions, pos, rational, scenario_state, shared};

pub mod adapters;
pub mod compare;
pub mod custom_pool;
pub mod evaluation;
pub mod model;
pub mod ops;
pub mod scope_pools;
pub mod sequence;
pub mod simulation;
pub mod source_analysis;
pub mod summaries;
pub mod sweep;
pub mod tool;
pub mod value_eval;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    ops::register(registry);
    tool::register(registry);
}
