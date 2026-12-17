//! Unknown keys inside an idea.
//!
//! Ported from `src/hoi4_agent_tools/reference/idea-keys.ts` (`ideaKeys`, `ideaKeyFindings`) in
//! packet at5-health.

use hoi4_engine::symbol_index::reader::Block;

use crate::ast::{assignments, block_of};
use crate::player_text::TextFinding;

/// Every key the base game's own `common/ideas/` files use inside an idea.
const IDEA_KEYS: [&str; 24] = [
    "allowed",
    "picture",
    "modifier",
    "removal_cost",
    "allowed_civil_war",
    "traits",
    "name",
    "research_bonus",
    "ai_will_do",
    "available",
    "equipment_bonus",
    "visible",
    "targeted_modifier",
    "ledger",
    "cancel",
    "cost",
    "do_effect",
    "on_remove",
    "on_add",
    "rule",
    "cancel_if_invalid",
    "allowed_to_remove",
    "level",
    "default",
];

/// The keys of an idea in `ideas = { <category> = { <idea> = { ... } } }` that no base-game idea
/// uses. `hidden` is an error that names the two valid forms; any other key is a warning.
pub fn idea_key_findings(root: &Block<'_>) -> Vec<TextFinding> {
    let mut findings = Vec::new();
    let empty = Block::default();
    for top in assignments(root) {
        if top.key.value != "ideas" {
            continue;
        }
        for category in assignments(block_of(top).unwrap_or(&empty)) {
            let Some(category_block) = block_of(category) else { continue };
            for idea in assignments(category_block) {
                let Some(body) = block_of(idea) else { continue };
                for entry in assignments(body) {
                    let key = entry.key.value.as_ref();
                    let lower = key.to_lowercase();
                    if IDEA_KEYS.contains(&lower.as_str()) {
                        continue;
                    }
                    let hidden = lower == "hidden";
                    let idea_name = idea.key.value.as_ref();
                    findings.push(TextFinding {
                        code: "SCRIPT_IDEA_KEY_UNKNOWN".into(),
                        command: key.to_string(),
                        offset: entry.key.start,
                        end: entry.end(),
                        message: if hidden {
                            format!("`hidden` is not a key of an idea ({idea_name}); the game stops reading the file at it (\"Unexpected token: hidden\") and skips the idea. Write the idea inside `hidden_ideas = {{ ... }}` or give it `ledger = hidden`.")
                        } else {
                            format!("`{key}` is not a key any base-game idea uses ({idea_name}), so the game may refuse the idea.")
                        },
                        status: Some(if hidden { "error" } else { "warning" }),
                    });
                }
            }
        }
    }
    findings
}
