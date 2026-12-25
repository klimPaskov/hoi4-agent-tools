//! HOI4 Script Extender as the reference tools know it: whether a mod uses it, and the page that
//! answers "what can it do".
//!
//! Adapted from `src/hoi4_agent_tools/reference/hse.ts` (`hseDocument`, `HSE_SKILL_NAME`) and
//! `usesExtender` in `reference/service.ts`. The list is the package's `hse-abilities.json`, the
//! same file the engine's `hse` checks judge mods with.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

/// The name under which `hoi4.skill` serves the list, and the file name search hits show.
pub const SKILL_NAME: &str = "script-extender";

#[derive(Deserialize)]
struct Catalog {
    game: String,
    present: String,
    abilities: Vec<Ability>,
    names: Vec<Name>,
}

#[derive(Deserialize)]
struct Ability {
    what: String,
    script: String,
    trigger: String,
    notes: String,
    state: String,
}

#[derive(Deserialize)]
struct Name {
    pattern: String,
    #[serde(rename = "type")]
    kind: String,
    scope: Option<String>,
    ability: usize,
}

/// A mod that ships the extender's presence stub or changes files through it.
pub fn uses_extender(mod_root: &Path) -> bool {
    mod_root.join("common").join("scripted_triggers").join("hse_present.txt").exists() || mod_root.join("hse").is_dir()
}

fn example(catalog: &Catalog, index: usize) -> String {
    let ability = &catalog.abilities[index];
    if ability.trigger.is_empty() {
        return String::new();
    }
    let own = |kind: &str| catalog.names.iter().find(|name| name.ability == index && name.kind == kind);
    let trigger = &ability.trigger;
    let (action, effect, flag) = (own("on_action"), own("effect"), own("flag"));
    if let Some(action) = action
        && flag.is_none()
    {
        return format!(
            "In a common/on_actions file of the mod:\n\n```\non_actions = {{\n\t{} = {{\n\t\teffect = {{ }}\n\t}}\n}}\n```\n\nFallback: the block idles without the extender. A periodic on_action can stand in, inside `if = {{ limit = {{ NOT = {{ {trigger} = yes }} }} }}`.",
            action.pattern
        );
    }
    let block =
        |line: String| format!("```\nif = {{\n\tlimit = {{ {trigger} = yes }}\n\t{line}\n}}\nelse = {{\n\t# what happens without the extender\n}}\n```");
    if let Some(effect) = effect {
        return block(format!("{} = yes", effect.pattern));
    }
    let Some(flag) = flag else {
        return "Fallback: without the extender the game's own file stays as it is.".to_owned();
    };
    static VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new("value = ([0-9]+)").expect("a valid pattern"));
    let written = match VALUE.captures(&ability.script) {
        None => flag.pattern.clone(),
        Some(found) => format!("{{ flag = {} value = {} }}", flag.pattern, &found[1]),
    };
    block(format!("set_{}_flag = {written}", flag.scope.as_deref().unwrap_or("null")))
}

/// A link into the extender's own page leads nowhere here, so it names that page.
fn linkless(text: &str) -> String {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\(#[^)]*\)").expect("a valid pattern"));
    LINK.replace_all(text, "${1} in the extender's docs/ABILITIES.md").into_owned()
}

fn render() -> String {
    let catalog: Catalog = serde_json::from_str(include_str!("../../../../src/hoi4_agent_tools/reference/hse-abilities.json"))
        .expect("hse-abilities.json is written by npm run hse:abilities");
    let present = &catalog.present;
    let mut lines: Vec<String> = vec![
        "# HOI4 Script Extender: what can the extender do".to_owned(),
        String::new(),
        format!(
            "For game {}. A mod uses it with ordinary script: on_actions named `hse_on_*`, flags that begin with `hse_`, and the triggers `{present}` and `hse_feature_*`.",
            catalog.game
        ),
        "Ship each trigger you ask as `common/scripted_triggers/<trigger>.txt`, unchanged. It answers no, the extender answers yes:".to_owned(),
        String::new(),
        "```".to_owned(),
        format!("{present} = {{\n\thidden_trigger = {{ always = no }}\n}}"),
        "```".to_owned(),
        String::new(),
        "\"Seen in the game\" means an earlier run exercised it; \"tested without the game\" means offline tests only. Use an unpacked mod and single player. Most flags take effect after a game hour."
            .to_owned(),
        String::new(),
    ];
    for ability in &catalog.abilities {
        lines.push(format!("- {}: {} ({}, {})", ability.what, linkless(&ability.script), ability.trigger, ability.state));
    }
    lines.push(String::new());
    for (index, ability) in catalog.abilities.iter().enumerate() {
        lines.extend([
            format!("## {}", ability.what),
            String::new(),
            format!("Script: {}", linkless(&ability.script)),
            format!("Stub trigger: `{0}` in `common/scripted_triggers/{0}.txt`", ability.trigger),
            format!("Limits: {}", linkless(&ability.notes)),
            format!("Proof: {}", ability.state),
            String::new(),
            example(&catalog, index),
            String::new(),
        ]);
    }
    lines.join("\n")
}

/// The whole list as one Markdown page: an overview, then one section per ability.
pub fn document() -> &'static str {
    static DOCUMENT: LazyLock<String> = LazyLock::new(render);
    &DOCUMENT
}
