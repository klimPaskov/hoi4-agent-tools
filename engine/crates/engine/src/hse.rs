//! HOI4 Script Extender: the names it adds, and the checks of a mod that uses them.
//!
//! The names come from `hse-abilities.json`, which `npm run hse:abilities` writes from the
//! extender's own `docs/abilities.json`. A file is read once, in `analysis::parse_file`, into
//! [`FileUses`]; [`run`] judges all files together and reports in the checked layer.
//!
//! | Code | Rule |
//! |---|---|
//! | `HSE_UNKNOWN_NAME` | An `hse_` flag, on_action or trigger the extender does not have |
//! | `HSE_FLAG_SCOPE` | An extender flag set, cleared or read as the wrong kind of flag |
//! | `HSE_STUB_MISSING` | A use without the stub trigger file that answers "no" without the extender |
//! | `HSE_STUB_CHANGED` | A stub that does not answer "no" |
//! | `HSE_UNLISTED_FEATURE` | A feature stub for something the shipped list does not have |
//! | `HSE_NO_FALLBACK` | A flag that changes the game, set where no caller asks whether the extender works. A warning only where the block does nothing else outside the setup at game start |
//! | `HSE_FLAGS_CANCEL` | Two flags set in one block that cancel each other |
//! | `HSE_NEVER_REOPENED` | A closed state or border that nothing opens again (information: a lasting wall is allowed) |

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use hoi4_syntax::{Block, Document, Entry, Value};
use serde::Deserialize;

use crate::analysis::Analysis;
use crate::findings::Severity;
use crate::index::Kind;

pub const CODES: &[&str] = &[
    "HSE_UNKNOWN_NAME",
    "HSE_FLAG_SCOPE",
    "HSE_STUB_MISSING",
    "HSE_STUB_CHANGED",
    "HSE_UNLISTED_FEATURE",
    "HSE_NO_FALLBACK",
    "HSE_FLAGS_CANCEL",
    "HSE_NEVER_REOPENED",
];

#[derive(Deserialize)]
struct Catalog {
    present: String,
    abilities: Vec<Ability>,
    names: Vec<Name>,
}

#[derive(Deserialize)]
struct Ability {
    trigger: String,
    cosmetic: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Name {
    pattern: String,
    #[serde(rename = "type")]
    kind: String,
    scope: Option<String>,
    ability: usize,
    #[serde(default)]
    any_ending: bool,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../src/hoi4_agent_tools/reference/hse-abilities.json"))
            .expect("hse-abilities.json is written by npm run hse:abilities")
    })
}

/// Whether `name` is written as `pattern`, whose `<placeholders>` stand for a number (`<a>`,
/// `<b>`, `<province>`), a word that starts with a letter (`<category>`) or any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some(open) = pattern.find('<') else { return pattern == name };
    let Some(rest) = name.strip_prefix(&pattern[..open]) else { return false };
    let close = open + pattern[open..].find('>').unwrap_or(0);
    let placeholder = &pattern[open + 1..close];
    let after = &pattern[close + 1..];
    (1..=rest.len()).filter(|&end| rest.is_char_boundary(end)).any(|end| {
        let part = &rest[..end];
        let fits = match placeholder {
            "a" | "b" | "province" => part.bytes().all(|b| b.is_ascii_digit()),
            "category" => part.starts_with(|c: char| c.is_ascii_alphabetic()),
            _ => true,
        };
        fits && matches(after, &rest[end..])
    })
}

fn find(name: &str) -> Option<&'static Name> {
    let names = &catalog().names;
    // An exact name before a pattern, so `hse_on_war_goals_read` is never read as one.
    names.iter().find(|n| n.pattern == name).or_else(|| {
        names.iter().find(|n| matches(&n.pattern, name) || (n.any_ending && name.strip_prefix(n.pattern.as_str()).is_some_and(|end| end.starts_with('_'))))
    })
}

/// The extender runs this on_action.
pub fn is_on_action(name: &str) -> bool {
    find(name).is_some_and(|n| n.kind == "on_action")
}

/// The extender reads or clears a flag of this name.
pub fn is_flag(name: &str) -> bool {
    find(name).is_some_and(|n| n.kind == "flag")
}

/// `hse_present` and the `hse_feature_*` triggers of the list.
fn is_listed_trigger(name: &str) -> bool {
    name == catalog().present || catalog().abilities.iter().any(|a| a.trigger == name)
}

/// Stubs a mod defines for its own native parts and missing-piece messages (INTERFACE.md).
fn is_own_stub(name: &str) -> bool {
    name.starts_with("hse_missing_") || name.starts_with("hse_native_")
}

/// A trigger that answers whether the extender, or a part of it, works.
fn asks(name: &str) -> bool {
    name == catalog().present || name.starts_with("hse_feature_") || is_own_stub(name)
}

/// The text before the first piece a script builds at run time.
fn stem(name: &str) -> Option<&str> {
    name.find(['[', '$', '@', '?', '^']).map(|at| &name[..at])
}

/// Whether a name built at run time can be one of the list.
fn stem_fits(stem: &str) -> bool {
    catalog().names.iter().any(|n| {
        let fixed = n.pattern.split('<').next().unwrap_or_default();
        fixed.starts_with(stem) || (n.pattern.contains('<') && stem.starts_with(fixed))
    })
}

/// Whether a name is written as one of an unlisted feature: the whole chain, plain or singular.
fn belongs_to(name: &str, features: &BTreeSet<&str>) -> bool {
    let Some(rest) = name.strip_prefix("hse_on_").or_else(|| name.strip_prefix("hse_")) else { return false };
    features.iter().any(|feature| {
        [*feature, feature.strip_suffix('s').unwrap_or(feature)].iter().any(|chain| rest.strip_prefix(chain).is_some_and(|after| after.starts_with('_')))
    })
}

/// Whether a listed name is at most two letters away, so the name is likely a typo of it.
fn nearly(name: &str, kind: &str) -> bool {
    closest(name, kind).is_some_and(|(distance, _)| distance <= 2)
}

fn suggestion(name: &str, kind: &str) -> Option<String> {
    closest(name, kind).filter(|(distance, _)| *distance <= 6).map(|(_, candidate)| candidate.to_string())
}

fn closest(name: &str, kind: &str) -> Option<(usize, &'static str)> {
    let distance = |a: &str, b: &str| {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut previous = row[0];
            row[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let next = (previous + usize::from(ca != *cb)).min(row[j] + 1).min(row[j + 1] + 1);
                previous = row[j + 1];
                row[j + 1] = next;
            }
        }
        row[b.len()]
    };
    let c = catalog();
    let candidates: Vec<&str> = if kind == "trigger" {
        c.abilities.iter().map(|a| a.trigger.as_str()).chain([c.present.as_str()]).collect()
    } else {
        c.names.iter().filter(|n| n.kind == kind && !n.pattern.contains('<')).map(|n| n.pattern.as_str()).collect()
    };
    candidates.into_iter().map(|candidate| (distance(name, candidate), candidate)).min()
}

// ---------------------------------------------------------------------------------------------
// Reading one file.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Set,
    Clear,
    Check,
}

#[derive(Clone, Debug)]
struct Flag {
    name: String,
    family: &'static str,
    op: Op,
    unit: u32,
    /// The block the command stands in, numbered within the file.
    block: u32,
    timed: bool,
    /// The block does nothing but set extender flags, so it is empty without the extender.
    alone: bool,
    start: u32,
    end: u32,
}

/// What one file says about the extender.
#[derive(Clone, Debug, Default)]
pub struct FileUses {
    /// The top definitions (effect, trigger, event, decision, focus, on_action) of the file.
    units: Vec<String>,
    flags: Vec<Flag>,
    /// Extender on_actions the file hooks, with their place.
    on_actions: Vec<(String, u32, u32)>,
    /// `(unit, name)`: a `name = yes`, `name = { }` or event call inside the unit.
    calls: Vec<(u32, String)>,
    /// `hse_` scripted triggers the file defines: name, answers "no", place.
    stubs: Vec<(String, bool, u32, u32)>,
}

impl FileUses {
    /// The memory the value holds, for the cache of unchanged files.
    pub(crate) fn weight(&self) -> usize {
        self.units.iter().map(|u| size_of::<String>() + u.len()).sum::<usize>()
            + self.flags.iter().map(|f| size_of::<Flag>() + f.name.len()).sum::<usize>()
            + self.on_actions.iter().map(|o| size_of::<(String, u32, u32)>() + o.0.len()).sum::<usize>()
            + self.calls.iter().map(|c| size_of::<(u32, String)>() + c.1.len()).sum::<usize>()
            + self.stubs.iter().map(|s| size_of::<(String, bool, u32, u32)>() + s.0.len()).sum::<usize>()
    }
}

struct Reader<'a> {
    doc: &'a Document,
    uses: FileUses,
    blocks: u32,
}

fn flag_command(key: &str) -> Option<(&'static str, Op)> {
    let (op, rest) = key.split_once('_')?;
    let op = match op {
        "set" | "modify" => Op::Set,
        "clr" => Op::Clear,
        "has" => Op::Check,
        _ => return None,
    };
    let family = ["country", "global", "state", "character", "unit_leader", "mio"].into_iter().find(|f| rest.strip_suffix("_flag") == Some(f))?;
    Some((family, op))
}

/// `always = no`, plain or inside `hidden_trigger`.
fn answers_no(doc: &Document, block: &Block) -> bool {
    let mut entries = block.entries();
    let (Some(only), None) = (entries.next(), entries.next()) else { return false };
    match (doc.key(only).as_ref(), &only.value) {
        ("always", Value::Scalar(t)) => doc.text(*t) == "no",
        ("hidden_trigger", Value::Block(inner)) => answers_no(doc, inner),
        _ => false,
    }
}

impl Reader<'_> {
    fn unit(&mut self, name: String) -> u32 {
        self.uses.units.push(name);
        u32::try_from(self.uses.units.len() - 1).unwrap_or(0)
    }

    fn walk(&mut self, block: &Block, unit: u32) {
        self.blocks += 1;
        let id = self.blocks;
        let first = self.uses.flags.len();
        let mut other = false;
        for entry in block.entries() {
            let key = self.doc.key(entry).into_owned();
            if let Some((family, op)) = flag_command(&key) {
                let before = self.uses.flags.len();
                self.flag(entry, family, op, unit, id);
                other |= self.uses.flags.len() == before;
                continue;
            }
            // A branch behind an extender trigger is nothing a player without it gets.
            let guarded = matches!(key.as_str(), "if" | "else_if")
                && entry
                    .value
                    .as_block()
                    .is_some_and(|branch| branch.entries().any(|e| self.doc.key(e) == "limit" && e.value.as_block().is_some_and(|limit| self.requires(limit))));
            other |= !guarded && !matches!(key.as_str(), "limit" | "trigger" | "name" | "ai_chance" | "id");
            match &entry.value {
                Value::Scalar(t) => {
                    let value = self.doc.text(*t);
                    if value == "yes" {
                        self.uses.calls.push((unit, key));
                    } else if key.ends_with("_event") {
                        self.uses.calls.push((unit, format!("event:{value}")));
                    }
                }
                value => {
                    let Some(inner) = value.as_block() else { continue };
                    if key.ends_with("_event") {
                        if let Some(t) = inner.entries().find(|e| self.doc.key(e) == "id").and_then(|e| e.value.as_scalar()) {
                            self.uses.calls.push((unit, format!("event:{}", self.doc.text(t))));
                        }
                    } else {
                        self.uses.calls.push((unit, key));
                    }
                    self.walk(inner, unit);
                }
            }
        }
        for flag in &mut self.uses.flags[first..] {
            if flag.block == id {
                flag.alone = !other;
            }
        }
    }

    /// A condition that only holds with the extender: an extender trigger asked plainly, not
    /// under `NOT` or `OR`.
    fn requires(&self, condition: &Block) -> bool {
        condition.entries().any(|entry| {
            let key = self.doc.key(entry);
            match &entry.value {
                Value::Scalar(t) => asks(&key) && self.doc.text(*t) == "yes",
                value => {
                    matches!(key.as_ref(), "AND" | "and" | "hidden_trigger" | "custom_trigger_tooltip")
                        && value.as_block().is_some_and(|inner| self.requires(inner))
                }
            }
        })
    }

    fn flag(&mut self, entry: &Entry, family: &'static str, op: Op, unit: u32, block: u32) {
        let mut timed = false;
        let token = match &entry.value {
            Value::Scalar(t) => Some(*t),
            value => value.as_block().and_then(|b| {
                timed = b.entries().any(|e| matches!(self.doc.key(e).as_ref(), "days" | "months" | "hours"));
                b.entries().find(|e| self.doc.key(e) == "flag").and_then(|e| e.value.as_scalar())
            }),
        };
        let Some(token) = token else { return };
        let name = self.doc.text(token).into_owned();
        if name.starts_with("hse_") {
            let place = self.doc.token(token);
            self.uses.flags.push(Flag { name, family, op, unit, block, timed, alone: false, start: place.start, end: place.end });
        }
    }

    /// The units of one file, by the folder that decides what a top entry is.
    fn file(&mut self, path: &str) {
        let doc = self.doc;
        for top in doc.root.entries() {
            let key = doc.key(top).into_owned();
            let Some(body) = top.value.as_block() else { continue };
            if path.starts_with("events/") {
                let id = body.entries().find(|e| doc.key(e) == "id").and_then(|e| e.value.as_scalar()).map(|t| doc.text(t).into_owned());
                let unit = self.unit(id.map_or(key, |id| format!("event:{id}")));
                self.walk(body, unit);
                continue;
            }
            if path.starts_with("common/scripted_triggers/") && key.starts_with("hse_") {
                let place = doc.token(top.key);
                self.uses.stubs.push((key.clone(), answers_no(doc, body), place.start, place.end));
            }
            // A container of definitions: the definitions are the units.
            let container = path.starts_with("common/on_actions/")
                || path.starts_with("common/decisions/")
                || (path.starts_with("common/national_focus/") && key == "focus_tree");
            if !container {
                let unit = self.unit(key);
                self.walk(body, unit);
                continue;
            }
            for child in body.entries() {
                let name = doc.key(child).into_owned();
                let Some(inner) = child.value.as_block() else { continue };
                if path.starts_with("common/on_actions/") && name.starts_with("hse_") {
                    let place = doc.token(child.key);
                    self.uses.on_actions.push((name.clone(), place.start, place.end));
                }
                let unit = self.unit(name);
                self.walk(inner, unit);
            }
        }
    }
}

/// Reads one script file. Only a file that names the extender or can call one of its users
/// matters, so every script file is read.
pub fn collect(doc: &Document, path: &str) -> FileUses {
    let mut reader = Reader { doc, uses: FileUses::default(), blocks: 0 };
    reader.file(path);
    reader.uses
}

// ---------------------------------------------------------------------------------------------
// Judging the files together.

/// Which definitions call which, and what each asks the extender.
struct Graph<'a> {
    callers: HashMap<&'a str, Vec<&'a str>>,
    asked: HashMap<&'a str, HashSet<&'a str>>,
    seen: HashMap<(&'a str, &'a str), bool>,
}

impl<'a> Graph<'a> {
    fn new(analysis: &'a Analysis) -> Self {
        let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut asked: HashMap<&str, HashSet<&str>> = HashMap::new();
        for p in &analysis.parsed {
            for (unit, callee) in &p.hse.calls {
                let caller = p.hse.units[*unit as usize].as_str();
                if asks(callee) {
                    asked.entry(caller).or_default().insert(callee.as_str());
                } else {
                    callers.entry(callee.as_str()).or_default().push(caller);
                }
            }
        }
        // A scripted trigger that asks passes the question on to whoever calls it.
        let mut open: Vec<(&str, &str)> = asked.iter().flat_map(|(name, triggers)| triggers.iter().map(|trigger| (*name, *trigger))).collect();
        while let Some((name, trigger)) = open.pop() {
            if !analysis.index.contains(Kind::ScriptedTrigger, name) {
                continue;
            }
            for &caller in callers.get(name).into_iter().flatten() {
                if asked.entry(caller).or_default().insert(trigger) {
                    open.push((caller, trigger));
                }
            }
        }
        Graph { callers, asked, seen: HashMap::new() }
    }

    /// The definition asks for this ability or for the extender itself, or every definition that
    /// calls it does. Asking for another ability answers nothing about this one. An extender
    /// on_action only runs with the extender.
    fn handled(&mut self, unit: &'a str, trigger: &'a str) -> bool {
        let present = catalog().present.as_str();
        if unit.starts_with("hse_on_") || self.asked.get(unit).is_some_and(|asked| asked.contains(trigger) || asked.contains(present)) {
            return true;
        }
        if let Some(&known) = self.seen.get(&(unit, trigger)) {
            return known;
        }
        // A call circle counts as handled by its other callers.
        self.seen.insert((unit, trigger), true);
        let callers = self.callers.get(unit).cloned().unwrap_or_default();
        let handled = !callers.is_empty() && callers.into_iter().all(|caller| self.handled(caller, trigger));
        self.seen.insert((unit, trigger), handled);
        handled
    }

    /// The definition only runs while a game is set up: `on_startup`, or effects that only it
    /// calls. Nothing is promised to the player there, so a map left as the game draws it takes
    /// nothing from them. An event is its own place: its window tells the player something.
    fn setup(&self, unit: &str, seen: &mut HashSet<String>) -> bool {
        if unit == "on_startup" {
            return true;
        }
        if unit.starts_with("event:") || !seen.insert(unit.to_string()) {
            return false;
        }
        self.callers.get(unit).is_some_and(|callers| !callers.is_empty() && callers.iter().all(|caller| self.setup(caller, seen)))
    }
}

struct Report {
    code: &'static str,
    severity: Severity,
    message: String,
    file: usize,
    start: u32,
    end: u32,
    subject: String,
    suggestion: Option<String>,
}

pub fn run(analysis: &mut Analysis) {
    let reports = judge(analysis);
    for r in reports {
        let mut f = analysis.finding(r.code, r.severity, r.message, r.file, r.start, r.end);
        f.subject = Some(r.subject);
        f.suggestion = r.suggestion;
        analysis.findings.push(f);
    }
}

fn kind_word(family: &str) -> &str {
    if family == "unit_leader" { "unit leader" } else { family }
}

/// The two flags of a pair that the documented rules let cancel each other, as one reason.
fn cancel(a: &Flag, b: &Flag) -> Option<&'static str> {
    if a.family != b.family || a.name == b.name {
        // Two speeds under one flag name are two values of it; the later one stands.
        return None;
    }
    let pair = |x: &str, y: &str| (a.name == x && b.name == y) || (a.name == y && b.name == x);
    if pair("hse_closed", "hse_open") {
        return Some("closed wins, so hse_open does nothing here");
    }
    if pair("hse_battle_retreat", "hse_battle_win") {
        return Some("a retreat and a win at once clear both flags and nothing happens");
    }
    if a.name.starts_with("hse_date_text_") && b.name.starts_with("hse_date_text_") {
        return Some("two different date texts leave the normal date");
    }
    let borders = |name: &str| {
        ["hse_border_closed_", "hse_border_open_", "hse_way_"].iter().find_map(|prefix| {
            let (x, y) = name.strip_prefix(prefix)?.split_once('_')?;
            let (x, y) = (x.parse::<u32>().ok()?, y.parse::<u32>().ok()?);
            Some((*prefix, x.min(y), x.max(y)))
        })
    };
    if let (Some(x), Some(y)) = (borders(&a.name), borders(&b.name))
        && (x.1, x.2) == (y.1, y.2)
        && x.0 != y.0
        && (x.0 == "hse_border_closed_" || y.0 == "hse_border_closed_")
    {
        return Some("a closed border wins, so the other flag does nothing");
    }
    let terrain = |name: &str| {
        let rest = name.strip_prefix("hse_terrain_")?;
        Some(match rest.split_once('_') {
            Some((province, category)) if province.bytes().all(|c| c.is_ascii_digit()) => (province.to_string(), category.to_string()),
            _ => (String::new(), rest.to_string()),
        })
    };
    if let (Some(x), Some(y)) = (terrain(&a.name), terrain(&b.name))
        && x.0 == y.0
        && x.1 != y.1
    {
        return Some("two terrain requests for one place cancel each other");
    }
    None
}

fn judge(analysis: &Analysis) -> Vec<Report> {
    let mut out = Vec::new();
    let target = analysis.target_layer();
    let in_target = |file: usize| Some(analysis.workspace.files[file].layer) == target;
    let c = catalog();
    let stubs: BTreeSet<&str> = analysis.parsed.iter().flat_map(|p| p.hse.stubs.iter().map(|s| s.0.as_str())).collect();
    let defined = |name: &str| analysis.index.contains(Kind::ScriptedTrigger, name) || stubs.contains(name);
    let mut graph = Graph::new(analysis);
    // A flag script reads itself is the mod's own, however unwisely it is named; a mistyped
    // extender flag is only ever set.
    let read: HashSet<&str> = analysis.parsed.iter().flat_map(|p| p.hse.flags.iter().filter(|f| f.op == Op::Check).map(|f| f.name.as_str())).collect();
    // A mod that ships a stub the list lacks builds on a newer extender or its own. Only the
    // names that carry that feature's whole chain are its names: `hse_feature_ship_names` covers
    // `hse_ship_name_..`, not every name with "ship" in it. One that is nearly a listed name
    // stays a warning.
    let unlisted: BTreeSet<&str> = stubs.iter().filter(|name| !is_listed_trigger(name)).filter_map(|name| name.strip_prefix("hse_feature_")).collect();
    let unknown = |name: &str, kind: &str| {
        if belongs_to(name, &unlisted) && !nearly(name, kind) { Severity::Info } else { Severity::Warning }
    };
    // Every clear anywhere, for the closures that must be opened again.
    let cleared: Vec<&Flag> = analysis.parsed.iter().flat_map(|p| p.hse.flags.iter().filter(|f| f.op == Op::Clear)).collect();
    let pair = |name: &str| {
        let (x, y) = name.strip_prefix("hse_border_closed_")?.split_once('_')?;
        Some(if x <= y { (x.to_string(), y.to_string()) } else { (y.to_string(), x.to_string()) })
    };
    let reopened = |flag: &Flag| {
        cleared.iter().any(|clear| {
            clear.family == flag.family
                && (clear.name == flag.name
                    || (pair(&flag.name).is_some() && pair(&clear.name) == pair(&flag.name))
                    || stem(&clear.name).is_some_and(|s| flag.name.starts_with(s))
                    || stem(&flag.name).is_some_and(|s| clear.name.starts_with(s)))
        })
    };

    let mut unclosed: BTreeSet<&str> = BTreeSet::new();
    for p in &analysis.parsed {
        if !in_target(p.file) {
            continue;
        }
        for (name, answers_no, start, end) in &p.hse.stubs {
            let listed = is_listed_trigger(name);
            let report =
                |code, severity, message| Report { code, severity, message, file: p.file, start: *start, end: *end, subject: name.clone(), suggestion: None };
            if !answers_no && (listed || name.starts_with("hse_feature_") || is_own_stub(name)) {
                out.push(report(
                    "HSE_STUB_CHANGED",
                    Severity::Error,
                    format!("the stub `{name}` must stay `{name} = {{ hidden_trigger = {{ always = no }} }}`: any other body answers for players without the extender"),
                ));
            }
            if !listed && name.starts_with("hse_feature_") {
                out.push(report(
                    "HSE_UNLISTED_FEATURE",
                    Severity::Info,
                    format!("the shipped extender list has no `{name}`: it stays \"no\" unless a newer extender or a build of your own answers it"),
                ));
            }
        }
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        for flag in &p.hse.flags {
            let report = |code, severity, message, suggestion| Report {
                code,
                severity,
                message,
                file: p.file,
                start: flag.start,
                end: flag.end,
                subject: flag.name.clone(),
                suggestion,
            };
            if let Some(prefix) = stem(&flag.name) {
                if !stem_fits(prefix) {
                    out.push(report("HSE_UNKNOWN_NAME", unknown(prefix, "stem"), format!("the extender has no flag that begins with `{prefix}`"), None));
                }
                if flag.op != Op::Set {
                    continue;
                }
            }
            let known = find(&flag.name).filter(|n| n.kind == "flag");
            if stem(&flag.name).is_none() {
                let Some(name) = known else {
                    out.push(report(
                        "HSE_UNKNOWN_NAME",
                        if read.contains(flag.name.as_str()) { Severity::Info } else { unknown(&flag.name, "flag") },
                        format!("the extender has no flag `{}`; `hse_` names belong to it, and it does nothing for this one", flag.name),
                        suggestion(&flag.name, "flag"),
                    ));
                    continue;
                };
                if name.scope.as_deref() != Some(flag.family) {
                    let right = name.scope.as_deref().unwrap_or_default();
                    out.push(report(
                        "HSE_FLAG_SCOPE",
                        Severity::Error,
                        format!("`{}` is a {right} flag: as a {} flag the extender never sees it", flag.name, kind_word(flag.family)),
                        Some(format!("set_{right}_flag")),
                    ));
                    continue;
                }
            }
            if flag.op != Op::Set {
                continue;
            }
            let Some(name) = known.or_else(|| {
                let prefix = stem(&flag.name)?;
                c.names.iter().find(|n| n.kind == "flag" && n.pattern.contains('<') && prefix.starts_with(n.pattern.split('<').next().unwrap_or_default()))
            }) else {
                continue;
            };
            let ability = &c.abilities[name.ability];
            if !ability.trigger.is_empty() && !defined(&ability.trigger) && seen.insert(("stub", &ability.trigger)) {
                out.push(report(
                    "HSE_STUB_MISSING",
                    if ability.cosmetic { Severity::Info } else { Severity::Warning },
                    format!(
                        "`{}` needs the stub `common/scripted_triggers/{}.txt` in the mod, so that script can ask whether it works",
                        flag.name, ability.trigger
                    ),
                    None,
                ));
            }
            if !ability.cosmetic && !graph.handled(&p.hse.units[flag.unit as usize], &ability.trigger) {
                let unit = &p.hse.units[flag.unit as usize];
                let missed = flag.alone && !graph.setup(unit, &mut HashSet::new());
                if seen.insert((unit.as_str(), name.pattern.as_str())) {
                    out.push(report(
                        "HSE_NO_FALLBACK",
                        if missed { Severity::Warning } else { Severity::Info },
                        format!(
                            "`{unit}` sets `{}` and neither it nor all of its callers ask `{}`: {}. Put it in `if = {{ limit = {{ {} = yes }} ... }}` with an `else`",
                            flag.name,
                            ability.trigger,
                            if flag.alone { "without the extender this block does nothing" } else { "without the extender only the rest of this block happens" },
                            ability.trigger
                        ),
                        Some(ability.trigger.clone()),
                    ));
                }
            }
            if !flag.timed && (flag.name == "hse_closed" || flag.name.starts_with("hse_border_closed_")) && !reopened(flag) && unclosed.insert(&flag.name) {
                out.push(report(
                    "HSE_NEVER_REOPENED",
                    Severity::Info,
                    format!(
                        "nothing clears `{}`, so it stays closed for the rest of the campaign; clear it with clr_{}_flag or set it with days",
                        flag.name, flag.family
                    ),
                    None,
                ));
            }
        }
        // Two commands of one block, without a clear of the first between them.
        let mut blocks: BTreeMap<u32, Vec<&Flag>> = BTreeMap::new();
        for flag in &p.hse.flags {
            let set = blocks.entry(flag.block).or_default();
            match flag.op {
                Op::Clear => set.retain(|f| f.name != flag.name),
                Op::Set if stem(&flag.name).is_none() => {
                    if let Some((other, why)) = set.iter().find_map(|other| Some((other, cancel(other, flag)?))) {
                        out.push(Report {
                            code: "HSE_FLAGS_CANCEL",
                            severity: Severity::Warning,
                            message: format!("`{}` and `{}` are set together: {why}", other.name, flag.name),
                            file: p.file,
                            start: flag.start,
                            end: flag.end,
                            subject: flag.name.clone(),
                            suggestion: None,
                        });
                    }
                    set.push(flag);
                }
                _ => {}
            }
        }
        for (name, start, end) in &p.hse.on_actions {
            let report = |code, severity, message, suggestion| Report {
                code,
                severity,
                message,
                file: p.file,
                start: *start,
                end: *end,
                subject: name.clone(),
                suggestion,
            };
            match find(name).filter(|n| n.kind == "on_action") {
                None => out.push(report(
                    "HSE_UNKNOWN_NAME",
                    unknown(name, "on_action"),
                    format!("the extender runs no on_action `{name}`, so this block never runs"),
                    suggestion(name, "on_action"),
                )),
                Some(known) => {
                    let trigger = &c.abilities[known.ability].trigger;
                    if !defined(trigger) {
                        out.push(report(
                            "HSE_STUB_MISSING",
                            Severity::Info,
                            format!("without the stub `common/scripted_triggers/{trigger}.txt` script cannot ask `{trigger}` and give a fallback for `{name}`"),
                            None,
                        ));
                    }
                }
            }
        }
        // Triggers the script asks. A defined one is the mod's stub; an undefined one is dropped
        // by the game, and the condition around it then passes.
        for command in p.facts.iter().flat_map(|f| f.commands.iter()) {
            let name = command.key.as_str();
            if !name.starts_with("hse_") || command.ctx != crate::context::Ctx::Trigger || defined(name) || stem(name).is_some() {
                continue;
            }
            let listed = is_listed_trigger(name) || is_own_stub(name);
            out.push(Report {
                code: if listed { "HSE_STUB_MISSING" } else { "HSE_UNKNOWN_NAME" },
                severity: Severity::Error,
                message: if listed {
                    format!(
                        "`{name}` is asked without its stub: ship `common/scripted_triggers/{name}.txt`, or the game drops the line and the condition passes"
                    )
                } else {
                    format!("the extender has no trigger `{name}`, and the mod defines none: the game drops the line and the condition passes")
                },
                file: p.file,
                start: command.start,
                end: command.end,
                subject: name.to_string(),
                suggestion: if listed { None } else { suggestion(name, "trigger") },
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_the_list_are_read_with_their_placeholders() {
        for name in ["hse_on_battle_won", "hse_on_technology_finished_radio", "hse_on_war_goals_read"] {
            assert!(is_on_action(name), "{name}");
        }
        for name in
            ["hse_closed", "hse_border_closed_375_6521", "hse_terrain_375_marsh", "hse_terrain_marsh", "hse_messages_hidden_mymod", "hse_date_text_my_key"]
        {
            assert!(is_flag(name), "{name}");
        }
        for name in ["hse_on_battle_drawn", "hse_border_closed_a_b", "hse_closed_now"] {
            assert!(!is_on_action(name) && !is_flag(name), "{name}");
        }
        assert_eq!(suggestion("hse_on_battle_win", "on_action").as_deref(), Some("hse_on_battle_won"));
        assert_eq!(suggestion("hse_feature_maps", "trigger").as_deref(), Some("hse_feature_map"));
    }
}
