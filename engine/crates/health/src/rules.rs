//! The engine's rules that judge one file only with the whole mod loaded: the script extender and
//! measured engine facts.
//!
//! Ported from `SCRIPT_RULE_CODES`, `isRuleCode` and `needsRules` of
//! `src/hoi4_agent_tools/reference/script-guard.ts` and `ruleFindings` of `reference/operations.ts`.

use std::sync::OnceLock;

use regex::Regex;

use crate::check::{self, EngineFinding};
use crate::jsre;
use crate::view::View;

/// Script validation's own certain findings, which the guard reports beside invented names.
pub const SCRIPT_RULE_CODES: [&str; 2] = ["SCRIPT_HSE_FROM_UNSET", "SCRIPT_CREATE_UNIT_IN_COUNTRY"];

/// Engine rules about the script extender and about measured engine facts.
pub fn is_rule_code(code: &str) -> bool {
    code.starts_with("HSE_")
        || [
            "LINT_CONSTANT_BASE_RANDOM",
            "LINT_OWNER_ID_ZERO",
            "LINT_CONSTANT_NOT_READ",
            "LINT_COPY_TAG_EVENT_TARGET",
            "LINT_MODIFIERS_HIDE_GAME",
            "LINT_STORED_TARGET_NOT_READ",
            "LINT_BORDER_WAR_INCOMPLETE",
        ]
        .contains(&code)
}

struct Lines {
    any: Vec<Regex>,
    comment: Regex,
    mtth_base: Regex,
    border_war: Regex,
    attacker: Regex,
    defender: Regex,
}

fn lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let must = |source: &str| jsre::must(source, true);
        Lines {
            any: [
                r"\bhse_",
                r#"\bai_will_do\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?\bbase\s*=\s*"?constant:"#,
                r"\b(?:OWNER|CONTROLLER)\.id\b",
                r"_tag\s*=\s*event_target:",
                r#"\b(?:add_opinion_modifier|reverse_add_opinion_modifier|remove_opinion_modifier|has_opinion|diplomatic_relation|add_to_war)\s*=\s*\{[^{}]*\b(?:target|country|enemy|targeted_alliance)\s*=\s*"?var:"#,
                r"\b(?:has_opinion|has_railway_level)\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?constant:",
                r#"\badd_tech_bonus\s*=\s*\{(?:[^{}]|\{[^{}]*\})*?\bbonus\s*=\s*"?constant:"#,
            ]
            .into_iter()
            .map(must)
            .collect(),
            comment: jsre::must(r"#[^\n]*", false),
            mtth_base: must(r#"\bbase\s*=\s*"?constant:"#),
            border_war: must(r"\bcancel_border_war\s*=\s*\{"),
            attacker: must(r"\battacker\b"),
            defender: must(r"\bdefender\b"),
        }
    })
}

/// Whether a file check needs the engine's whole-mod check, which takes seconds on a large mod:
/// only for a file that names the extender or holds a line a measured rule can report.
pub fn needs_rules(relative: &str, bytes: &[u8]) -> bool {
    let file = relative.replace('\\', "/").to_lowercase();
    if let Some(name) = file.strip_prefix("common/modifiers/") {
        return name < "00_static_modifiers.txt";
    }
    let lines = lines();
    let text: String = bytes.iter().map(|&b| char::from(b)).collect();
    let code = lines.comment.replace_all(&text, "");
    if file.starts_with("common/mtth/") && lines.mtth_base.is_match(&code) {
        return true;
    }
    lines.any.iter().any(|line| line.is_match(&code))
        // Only a border war that lacks a side.
        || lines.border_war.find_iter(&code).any(|start| {
            let block = code[start.end()..].split(['{', '}']).next().unwrap_or_default();
            !(lines.attacker.is_match(block) && lines.defender.is_match(block))
        })
}

/// The extender and measured-fact findings of one mod file.
pub fn rule_findings(view: &View, relative: &str) -> Vec<EngineFinding> {
    let report = check::run(view);
    let wanted = relative.replace('\\', "/").to_lowercase();
    let layer = report.layer;
    report
        .findings
        .into_iter()
        .filter(|f| is_rule_code(&f.code) && f.severity != "info" && Some(&f.layer) == layer.as_ref() && f.path.to_lowercase() == wanted)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_check_loads_the_whole_mod_for_every_line_a_measured_rule_reports() {
        for (file, text) in [
            ("events/a.txt", "set_state_flag = hse_closed"),
            ("common/decisions/a.txt", "ai_will_do = { modifier = { factor = 2 } base = constant:a.b }"),
            ("common/mtth/a.txt", "w = { base = constant:a.b }"),
            ("events/a.txt", "has_opinion = { target = ROOT value > constant:a.b }"),
            ("events/a.txt", "has_railway_level = { level = constant:a.b state = 1 }"),
            ("events/a.txt", "add_tech_bonus = { bonus = constant:a.b category = x }"),
            ("events/a.txt", "add_opinion_modifier = { target = var:x modifier = m }"),
            ("events/a.txt", "cancel_border_war = { attacker = var:a }"),
            ("events/a.txt", "set_variable = { x = OWNER.id }"),
            ("common/modifiers/00_a.txt", "m = { }"),
        ] {
            assert!(needs_rules(file, text.as_bytes()), "{text}");
        }
    }

    #[test]
    fn and_not_for_the_same_words_where_nothing_can_be_wrong() {
        for (file, text) in [
            ("events/a.txt", "ai_chance = { base = constant:a.b }"),
            ("events/a.txt", "declare_war_on = { target = var:x } add_claim_by = var:x"),
            ("events/a.txt", "cancel_border_war = { defender = var:d attacker = var:a }"),
            ("events/a.txt", "# hse_closed was here"),
            ("common/modifiers/zz_a.txt", "m = { }"),
        ] {
            assert!(!needs_rules(file, text.as_bytes()), "{text}");
        }
    }
}
