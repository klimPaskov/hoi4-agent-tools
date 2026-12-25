//! Reference search ranking and the reference tools.
//!
//! Each tool is an engine operation named `tool.<name>`: it takes the `ToolRequest` frame and
//! answers the tool's `OperationResult` (docs/rust-port.md). `hoi4.compat_check` is here; the
//! other reference tools are ported on their own branch.

pub mod compat;
pub mod paths;
pub mod util;

use hoi4_core::ops::Registry;
use serde_json::Value;

use crate::util::run_tool;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.compat_check", |_context, request: &Value, _payload| run_tool(request, compat::compat_check));
}
