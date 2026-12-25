//! Impact, mechanic, package and scenario tests and the condition model (packet P8 and at5-impact).
//!
//! Each adapted file names its TypeScript source in its header and in this crate's
//! `PROVENANCE.md`. Only this crate's packet edits files under `crates/impact/`.

mod artifact;
mod graph;
mod impact;
mod interpreter;
mod mechanic;
mod model;
mod overlay;
mod package;
mod scenario;
mod semantic;
mod snapshot;
mod suggestions;
mod suites;
mod wire;
mod workspace;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    impact::register(registry);
    package::register(registry);
    mechanic::register(registry);
    scenario::register(registry);
}
