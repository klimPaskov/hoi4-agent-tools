//! The focus tools in Rust: `tool.focus_inspect`, `tool.focus_render` and `tool.focus_rewrite`
//! (packet at5-focus).
//!
//! Ported from `src/hoi4_agent_tools/focus/`; each adapted file names its source in its header and
//! in this crate's `PROVENANCE.md`. Only this crate's packet edits files under `crates/focus-write/`.

pub mod change;
pub mod compact;
pub mod compiler;
pub mod diagnostic_collector;
pub mod drift;
pub mod engine_layout;
pub mod error;
pub mod geometry;
pub mod importer;
pub mod layout;
pub mod limits;
pub mod lint;
pub mod model;
pub mod native_effects;
pub mod planning;
pub mod quality;
pub mod scenario;
pub mod source_update;
pub mod tool;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    let _ = registry;
}
