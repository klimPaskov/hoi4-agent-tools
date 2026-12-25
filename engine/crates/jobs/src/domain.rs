//! The domain tools that run as durable jobs.
//!
//! Adapted from `src/hoi4_agent_tools/core/domain-tools.ts`, commit `b55a8aad`, with `hoi4.oob_write` of `4a5ff09d`. Task routing,
//! worker admission and job validation all read this one list.

pub const DOMAIN_TOOL_NAMES: [&str; 29] = [
    "hoi4.impact_inspect",
    "hoi4.decision_inspect",
    "hoi4.mechanic_test",
    "hoi4.package_check",
    "hoi4.scenario_test",
    "hoi4.event_inspect",
    "hoi4.event_render",
    "hoi4.tech_inspect",
    "hoi4.tech_render",
    "hoi4.probability_inspect",
    "hoi4.probability_analyze",
    "hoi4.map_inspect",
    "hoi4.map_rewrite",
    "hoi4.localisation_write",
    "hoi4.idea_write",
    "hoi4.oob_write",
    "hoi4.character_write",
    "hoi4.country_write",
    "hoi4.event_write",
    "hoi4.decision_write",
    "hoi4.tech_write",
    "hoi4.doctrine_write",
    "hoi4.common_write",
    "hoi4.gui_inspect",
    "hoi4.gui_render",
    "hoi4.gui_rewrite",
    "hoi4.focus_inspect",
    "hoi4.focus_render",
    "hoi4.focus_rewrite",
];

/// Domain tools that change mod source.
pub const MUTATION_TOOL_NAMES: [&str; 13] = [
    "hoi4.gui_rewrite",
    "hoi4.map_rewrite",
    "hoi4.localisation_write",
    "hoi4.idea_write",
    "hoi4.oob_write",
    "hoi4.character_write",
    "hoi4.country_write",
    "hoi4.event_write",
    "hoi4.decision_write",
    "hoi4.tech_write",
    "hoi4.doctrine_write",
    "hoi4.common_write",
    "hoi4.focus_rewrite",
];

pub fn is_domain_tool(name: &str) -> bool {
    DOMAIN_TOOL_NAMES.contains(&name)
}

pub fn is_mutation_tool(name: &str) -> bool {
    MUTATION_TOOL_NAMES.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mutation_tool_is_a_domain_tool() {
        for name in MUTATION_TOOL_NAMES {
            assert!(is_domain_tool(name), "{name}");
        }
        assert!(!is_domain_tool("hoi4.job_inspect"));
        assert!(!is_mutation_tool("hoi4.map_inspect"));
    }
}
