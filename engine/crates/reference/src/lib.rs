//! Reference search ranking and the reference tools (packet at5-reference).
//!
//! Adapted from `src/hoi4_agent_tools/reference/` and the inspect tools of the TypeScript server;
//! each adapted file names its source in its header and in this crate's `PROVENANCE.md`. Every
//! tool is an engine operation named `tool.<name>`: it takes the `ToolRequest` frame
//! (`arguments` and the resolved `workspace`) and answers the tool's `OperationResult`.

pub mod clausewitz;
pub mod compat;
pub mod docs_pack;
pub mod game_text;
pub mod hse;
pub mod inspect;
pub mod known_mistakes;
pub mod lines;
pub mod mod_index;
pub mod paths;
pub mod ranking;
pub mod scan;
pub mod service;
pub mod skills;
pub mod source_lookup;
pub mod util;

use hoi4_core::ops::Registry;
use serde_json::Value;

use crate::util::run_tool;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    macro_rules! tool {
        ($name:literal, $run:path) => {
            registry.add_fn($name, |_context, request: &Value, _payload| run_tool(request, $run));
        };
    }
    tool!("tool.reference_search", service::reference_search);
    tool!("tool.reference_read", service::reference_read);
    tool!("tool.reference_context", service::reference_context);
    tool!("tool.skill", skills::skill_tool);
    registry.add_fn("tool.compat_check", |_context, request: &Value, _payload| run_tool(request, compat::compat_check));
    tool!("tool.localisation_inspect", inspect::localisation_inspect);
    tool!("tool.idea_inspect", inspect::idea_inspect);
    tool!("tool.system_inspect", inspect::system_inspect);
    tool!("tool.unit_inspect", inspect::unit_inspect);
    tool!("tool.asset_inspect", inspect::asset_inspect);
    tool!("tool.mod_index", mod_index::mod_index);
    tool!("tool.source_lookup", source_lookup::source_lookup);
}
