//! HOI4 Script Extender as a single file check names it: its commands and flags, from the list the
//! server ships.
//!
//! Ported from the parts of `src/hoi4_agent_tools/reference/hse.ts` that script validation reads.
//! Whole mods are judged by `hoi4_engine::hse` with the same list.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;

const CATALOGUE_JSON: &str = include_str!("../../../../src/hoi4_agent_tools/reference/hse-abilities.json");

#[derive(Deserialize)]
struct Ability {
    trigger: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Name {
    pattern: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub scope: Option<String>,
    #[serde(default)]
    any_ending: bool,
}

/// FROM and FROM.FROM of an on_action the extender runs; `None` is unset.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scopes {
    pub from: Option<String>,
    pub from_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    present: String,
    abilities: Vec<Ability>,
    names: Vec<Name>,
    on_actions: HashMap<String, Option<Scopes>>,
}

struct Catalogue {
    file: File,
    patterns: Vec<Regex>,
}

fn expression(name: &Name) -> Regex {
    let mut source = String::from("^");
    let mut rest = name.pattern.as_str();
    while let Some((before, after)) = rest.split_once('<') {
        let Some((key, after)) = after.split_once('>') else { break };
        source.push_str(&regex::escape(before));
        source.push_str(match key {
            "a" | "b" | "province" => "[0-9]+",
            "category" => "[A-Za-z].*",
            _ => ".+",
        });
        rest = after;
    }
    source.push_str(&regex::escape(rest));
    if name.any_ending {
        source.push_str("(?:_.+)?");
    }
    source.push('$');
    Regex::new(&source).expect("built from escaped text")
}

fn catalogue() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        let file: File = serde_json::from_str(CATALOGUE_JSON).expect("hse-abilities.json is written by npm run hse:abilities");
        let patterns = file.names.iter().map(expression).collect();
        Catalogue { file, patterns }
    })
}

/// The listed name `name` is written as: an exact one before a pattern.
pub fn find(name: &str) -> Option<&'static Name> {
    let catalogue = catalogue();
    let names = &catalogue.file.names;
    names.iter().find(|n| n.pattern == name).or_else(|| catalogue.patterns.iter().position(|re| re.is_match(name)).map(|i| &names[i]))
}

/// `hse_present` and the `hse_feature_*` triggers of the list, each once.
pub fn triggers() -> Vec<&'static str> {
    let file = &catalogue().file;
    let mut found: Vec<&'static str> = vec![&file.present];
    for ability in &file.abilities {
        if !found.contains(&ability.trigger.as_str()) {
            found.push(&ability.trigger);
        }
    }
    found
}

pub fn flag_names() -> Vec<&'static str> {
    catalogue().file.names.iter().filter(|n| n.kind == "flag" && !n.pattern.contains('<')).map(|n| n.pattern.as_str()).collect()
}

/// The scopes of an on_action the extender runs; ROOT is a country in all of them.
pub fn on_action_scopes(name: &str) -> Option<&'static Scopes> {
    let found = find(name).filter(|n| n.kind == "on_action")?;
    catalogue().file.on_actions.get(&found.pattern)?.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_name_with_its_placeholders_and_nothing_else() {
        for name in [
            "hse_on_battle_lost",
            "hse_on_war_goal_state_annex_state",
            "hse_on_war_goals_read",
            "hse_border_closed_375_6521",
            "hse_terrain_375_marsh",
            "hse_messages_hidden_mymod",
        ] {
            assert!(find(name).is_some(), "{name}");
        }
        for name in ["hse_on_battle_drawn", "hse_border_closed_a_b", "hse_nothing"] {
            assert!(find(name).is_none(), "{name}");
        }
        assert_eq!(find("hse_terrain_375_marsh").and_then(|n| n.scope.as_deref()), Some("global"));
        assert_eq!(find("hse_terrain_marsh").and_then(|n| n.scope.as_deref()), Some("state"));
    }

    #[test]
    fn knows_the_triggers_and_the_scopes_of_every_on_action() {
        assert!(triggers().contains(&"hse_present"));
        for name in catalogue().file.names.iter().filter(|n| n.kind == "on_action") {
            let mut written = name.pattern.clone();
            if let (Some(open), Some(close)) = (written.find('<'), written.find('>')) {
                written.replace_range(open..=close, "x");
            }
            assert!(on_action_scopes(&written).is_some(), "{}", name.pattern);
        }
    }
}
