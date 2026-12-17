//! The registry of engine operations, shared by `hoi4-engine serve` and the `hoi4-agent-tools`
//! MCP server.

/// The ops of the ported crates (ADR 0091). Every crate's `register` is called here once, so a
/// packet adds an op in its own crate without editing this file.
pub fn build_registry() -> hoi4_core::ops::Registry {
    let mut registry = hoi4_core::ops::Registry::new();
    hoi4_txn::register(&mut registry);
    hoi4_artifacts::register(&mut registry);
    hoi4_jobs::register(&mut registry);
    hoi4_tech::register(&mut registry);
    hoi4_event::register(&mut registry);
    hoi4_decision::register(&mut registry);
    hoi4_probability::register(&mut registry);
    hoi4_impact::register(&mut registry);
    hoi4_health::register(&mut registry);
    hoi4_script_write::register(&mut registry);
    hoi4_focus_write::register(&mut registry);
    hoi4_gui::register(&mut registry);
    hoi4_map::register(&mut registry);
    hoi4_reference::register(&mut registry);
    hoi4_server::register(&mut registry);
    registry
}
