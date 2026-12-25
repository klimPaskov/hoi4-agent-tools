//! Engine-controlled GUI state.
//!
//! Some vanilla windows are not scripted: the game itself shows one branch of a window and picks
//! an icon frame from the player's country. This module models those decisions from the scenario
//! country. An explicit scenario value, visibility entry or selected frame always wins.
//!
//! Adapted from `src/hoi4_agent_tools/gui/native-state.ts` (main 2be6b32).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use hoi4_engine::symbol_index::reader::{Entry, Value as Node, decode, parse_clausewitz};
use regex::Regex;
use serde_json::Value;

use crate::source_graph::SourceFile;
use crate::types::GuiPreviewScenario;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeFactionRole {
    None,
    Member,
    Leader,
}

/// Where a fact came from, for the fidelity report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactSource {
    Scenario,
    History,
    Unknown,
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeFactSources {
    pub ideology: FactSource,
    pub faction: FactSource,
    pub balance_of_power: FactSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeCountryState {
    pub tag: Option<String>,
    /// Ruling ideology group, such as `democratic`.
    pub ideology: Option<String>,
    pub faction: NativeFactionRole,
    pub balance_of_power: bool,
    pub sources: NativeFactSources,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeWindowState {
    /// Element visibility the game decides; combined below explicit scenario visibility.
    pub visibility: BTreeMap<String, bool>,
    /// One-based frame values for icons whose frame the game picks from country state.
    pub values: BTreeMap<String, usize>,
    /// Fixed-vocabulary sentences describing each decision for the fidelity report.
    pub notes: Vec<String>,
    pub state: Option<NativeCountryState>,
    pub approximations: Option<Vec<String>>,
    /// Engine-owned selectors brought in front of their root's ordinary children when shown.
    pub foreground: Option<Vec<String>>,
}

struct Branch {
    element: &'static str,
    shown: fn(&NativeCountryState) -> bool,
    describe: &'static str,
}

/// Windows whose branches the engine selects, keyed by the window's root element name.
fn native_branches(window_name: &str) -> Option<[Branch; 4]> {
    (window_name == "countrypoliticsview").then(|| {
        [
            Branch { element: "no_faction", shown: |state| state.faction == NativeFactionRole::None, describe: "the country is not in a faction" },
            Branch { element: "original_in_faction", shown: |state| state.faction == NativeFactionRole::Leader, describe: "the country leads its faction" },
            Branch {
                element: "in_faction",
                shown: |state| state.faction == NativeFactionRole::Member,
                describe: "the country is a member of a faction it does not lead",
            },
            Branch { element: "power_balance_button", shown: |state| state.balance_of_power, describe: "the country has an active balance of power" },
        ]
    })
}

/// Icons whose frame the game picks from the ruling ideology, as the ideology group at each
/// one-based frame.
const IDEOLOGY_FRAME_ICONS: [(&str, [&str; 4]); 1] = [("pol_faction_icon", ["fascism", "communism", "democratic", "neutrality"])];

fn date_key(year: i64, month: i64, day: i64) -> i64 {
    year * 10_000 + month * 100 + day
}

fn scenario_date(scenario: &GuiPreviewScenario) -> i64 {
    let mut parts = scenario.date.as_deref().unwrap_or("1936.1.1").split('.').map(|part| part.parse::<i64>().unwrap_or(0));
    let year = parts.next().unwrap_or(1936);
    let month = parts.next().unwrap_or(1);
    let day = parts.next().unwrap_or(1);
    date_key(year, month, day)
}

fn is_name(value: &str) -> bool {
    (2..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn country_value<'s>(scenario: &'s GuiPreviewScenario, key: &str) -> Option<&'s Value> {
    scenario.country.as_ref()?.get(key)
}

fn scenario_country_tag(scenario: &GuiPreviewScenario) -> Option<String> {
    ["tag", "countryTag", "GetTag"].iter().filter_map(|key| country_value(scenario, key)?.as_str()).find(|value| is_name(value)).map(str::to_uppercase)
}

fn scenario_string(scenario: &GuiPreviewScenario, keys: &[&str]) -> Option<String> {
    keys.iter().filter_map(|key| country_value(scenario, key)?.as_str()).find(|value| is_name(value)).map(str::to_lowercase)
}

fn scenario_boolean(scenario: &GuiPreviewScenario, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|key| match country_value(scenario, key)? {
        Value::Bool(value) => Some(*value),
        Value::String(value) if value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true") => Some(true),
        Value::String(value) if value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    })
}

const IDEOLOGY_KEYS: [&str; 3] = ["ideology", "rulingIdeology", "countryIdeology"];
const BALANCE_KEYS: [&str; 3] = ["balanceOfPower", "hasBalanceOfPower", "powerBalance"];

fn explicit_faction(scenario: &GuiPreviewScenario) -> Option<NativeFactionRole> {
    match scenario_string(scenario, &["faction", "factionRole"]).as_deref() {
        Some("none") => return Some(NativeFactionRole::None),
        Some("member") => return Some(NativeFactionRole::Member),
        Some("leader") => return Some(NativeFactionRole::Leader),
        _ => {}
    }
    if scenario_boolean(scenario, &["factionLeader", "isFactionLeader"]) == Some(true) {
        return Some(NativeFactionRole::Leader);
    }
    scenario_boolean(scenario, &["inFaction", "isInFaction", "faction"]).map(|member| if member { NativeFactionRole::Member } else { NativeFactionRole::None })
}

/// What history says about one country.
#[derive(Default)]
struct HistoryFacts {
    ideology: Option<String>,
    creates_faction: bool,
    power_balance: bool,
}

type Members = HashMap<String, HashSet<String>>;

/// The date of a `Y.M.D` block key.
fn dated_key(key: &str) -> Option<i64> {
    let number = |text: &str, maximum: usize| {
        (!text.is_empty() && text.len() <= maximum && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse::<i64>().ok()).flatten()
    };
    let mut parts = key.split('.');
    let (Some(year), Some(month), Some(day), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return None };
    Some(date_key(number(year, 4)?, number(month, 2)?, number(day, 2)?))
}

fn visit_history(entries: &[Entry<'_>], cutoff: i64, facts: &mut HistoryFacts, members: &mut Members, owner: &str) {
    for entry in entries {
        let Entry::Assignment(assignment) = entry else { continue };
        let key = assignment.key.value.as_ref();
        if let Some(date) = dated_key(key) {
            // A dated block applies from its date; later blocks have not happened yet.
            if let Node::Block(block) = &assignment.value
                && date <= cutoff
            {
                visit_history(&block.entries, cutoff, facts, members, owner);
            }
            continue;
        }
        match (key, &assignment.value) {
            ("set_politics", Node::Block(block)) => {
                let party = block.assignments().find(|inner| inner.key.value == "ruling_party");
                if let Some(Node::Scalar(party)) = party.map(|inner| &inner.value) {
                    facts.ideology = Some(party.value.to_lowercase());
                }
            }
            ("create_faction" | "create_faction_from_template", _) => facts.creates_faction = true,
            ("set_power_balance", _) => facts.power_balance = true,
            ("remove_power_balance", _) => facts.power_balance = false,
            ("add_to_faction", Node::Scalar(added)) if added.value.to_uppercase() != owner => {
                members.entry(added.value.to_uppercase()).or_default().insert(owner.to_string());
            }
            // Conditions such as DLC checks cannot be evaluated here; their content is treated
            // as part of the start, which matches a fully owned game.
            ("if" | "else" | "else_if", Node::Block(block)) => visit_history(&block.entries, cutoff, facts, members, owner),
            _ => {}
        }
    }
}

static HISTORY_FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^history/countries/([A-Za-z0-9_]{2,64})(?:\s*-[^/]*)?\.txt$").expect("a fixed pattern"));

fn history_tag(file: &SourceFile) -> Option<String> {
    let path = file.relative_path.replace('\\', "/");
    HISTORY_FILE.captures(&path).map(|found| found[1].to_uppercase())
}

struct History {
    facts: HistoryFacts,
    member_of_faction: bool,
}

/// The history of a tag, or `None` when no file is the country's own.
fn history_state(tag: &str, files: &[SourceFile], cutoff: i64) -> Option<History> {
    let mut facts = HistoryFacts::default();
    // `add_to_faction = X` in a leader's history adds X to that leader's faction.
    let mut additions = Members::new();
    let mut found = false;
    for file in files.iter().filter(|file| !file.shadowed && file.relative_path.starts_with("history/countries/")) {
        let Some(file_tag) = history_tag(file) else { continue };
        let owned = file_tag == tag;
        if owned {
            found = true;
        } else if !file.bytes.windows(b"add_to_faction".len()).any(|window| window == b"add_to_faction") {
            continue;
        }
        let (text, lossy) = decode(&file.bytes);
        let document = parse_clausewitz(&text, file.bytes.len(), lossy);
        let mut others = HistoryFacts::default();
        let target = if owned { &mut facts } else { &mut others };
        visit_history(&document.root.entries, cutoff, target, &mut additions, &file_tag);
    }
    let member_of_faction = additions.get(tag).is_some_and(|members| !members.is_empty());
    found.then_some(History { facts, member_of_faction })
}

/// Resolve the country facts the engine would use, explicit scenario values first.
pub fn resolve_native_country_state(scenario: &GuiPreviewScenario, files: &[SourceFile]) -> NativeCountryState {
    let tag = scenario_country_tag(scenario);
    let known = tag.as_deref().and_then(|tag| history_state(tag, files, scenario_date(scenario)));
    let ideology_from_scenario = scenario_string(scenario, &IDEOLOGY_KEYS);
    let faction_from_scenario = explicit_faction(scenario);
    let balance_from_scenario = scenario_boolean(scenario, &BALANCE_KEYS);
    let history_ideology = known.as_ref().and_then(|history| history.facts.ideology.clone());
    let fallback = if known.is_some() { FactSource::History } else { FactSource::Default };
    let sources = NativeFactSources {
        ideology: if ideology_from_scenario.is_some() {
            FactSource::Scenario
        } else if history_ideology.is_some() {
            FactSource::History
        } else {
            FactSource::Unknown
        },
        faction: if faction_from_scenario.is_some() { FactSource::Scenario } else { fallback },
        balance_of_power: if balance_from_scenario.is_some() { FactSource::Scenario } else { fallback },
    };
    let faction = faction_from_scenario.unwrap_or_else(|| match &known {
        Some(history) if history.facts.creates_faction => NativeFactionRole::Leader,
        Some(history) if history.member_of_faction => NativeFactionRole::Member,
        _ => NativeFactionRole::None,
    });
    NativeCountryState {
        tag,
        ideology: ideology_from_scenario.or(history_ideology),
        faction,
        balance_of_power: balance_from_scenario.unwrap_or_else(|| known.is_some_and(|history| history.facts.power_balance)),
        sources,
    }
}

/// Whether any native decision can apply to this window.
pub fn window_has_native_state(window_name: &str, element_names: &HashSet<String>) -> bool {
    window_name == "countrydivisiondesignerview"
        || native_branches(window_name).is_some()
        || IDEOLOGY_FRAME_ICONS.iter().any(|(name, _)| element_names.contains(*name))
}

fn division_designer(element_names: &HashSet<String>, scenario: &GuiPreviewScenario) -> NativeWindowState {
    let hq = scenario.values.get("countrydivisiondesignerview.hq") == Some(&Value::Bool(true));
    let panel = scenario.values.get("countrydivisiondesignerview.panel").and_then(Value::as_str);
    let mut visibility = BTreeMap::new();
    for name in ["hq_overlay_images", "subunits_hq", "hq_view", "hq_title", "hq_badge"] {
        if element_names.contains(name) {
            visibility.insert(name.to_string(), hq);
        }
    }
    for name in ["subunits", "non_hq_view", "division_title", "division_composition_label", "combat_width_view"] {
        if element_names.contains(name) {
            visibility.insert(name.to_string(), !hq);
        }
    }
    let selectors = ["designerregimentswindow", "division_equipment_view", "div_templ_custom_icon_view", "div_template_select_model", "niche_icon_selector"];
    for name in selectors {
        if element_names.contains(name) {
            visibility.insert(name.to_string(), panel == Some(name));
        }
    }
    let branch = if hq { "HQ" } else { "division" };
    NativeWindowState {
        visibility,
        foreground: Some(selectors.map(str::to_string).to_vec()),
        notes: vec![format!("Division designer uses the {branch} branch and only the explicitly selected native selector panel.")],
        approximations: Some(vec![
            "Native division state is a preview convention: defaults to a division with selectors closed. Set values countrydivisiondesignerview.hq and countrydivisiondesignerview.panel, or explicit element visibility. Engine-populated rows and statistics require scenario bindings."
                .to_string(),
        ]),
        ..NativeWindowState::default()
    }
}

/// The engine-selected branches and frames for a scene, below any explicit scenario input.
pub fn native_window_state(
    window_name: &str,
    element_names: &HashSet<String>,
    scenario: &GuiPreviewScenario,
    files: &[SourceFile],
) -> Option<NativeWindowState> {
    if !window_has_native_state(window_name, element_names) {
        return None;
    }
    if window_name == "countrydivisiondesignerview" {
        return Some(division_designer(element_names, scenario));
    }
    let state = resolve_native_country_state(scenario, files);
    let mut result = NativeWindowState::default();
    let subject = state.tag.as_deref().unwrap_or("the scenario country");
    for rule in native_branches(window_name).into_iter().flatten() {
        let shown = (rule.shown)(&state);
        result.visibility.insert(rule.element.to_string(), shown);
        let verb = if shown { "is shown" } else { "is hidden" };
        result.notes.push(format!("{} {verb} for {subject}; the game shows it only when {}.", rule.element, rule.describe));
    }
    for (name, order) in IDEOLOGY_FRAME_ICONS {
        let Some(ideology) = state.ideology.as_deref() else { continue };
        if !element_names.contains(name) {
            continue;
        }
        let Some(index) = order.iter().position(|candidate| *candidate == ideology) else { continue };
        result.values.insert(format!("{name}.frame"), index + 1);
        result.notes.push(format!("{name} shows the {ideology} frame for {subject}."));
    }
    result.state = Some(state);
    Some(result)
}

/// Whether the scenario needs history to resolve its native state, and so to be scanned.
pub fn scenario_needs_country_history(scenario: &GuiPreviewScenario) -> bool {
    scenario_country_tag(scenario).is_some()
        && (scenario_string(scenario, &IDEOLOGY_KEYS).is_none() || explicit_faction(scenario).is_none() || scenario_boolean(scenario, &BALANCE_KEYS).is_none())
}
