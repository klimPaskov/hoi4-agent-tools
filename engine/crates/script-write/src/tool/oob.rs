//! `tool.oob_write`: add, replace or remove one block of a mod `history/units` file, and with
//! `wireOob` set the `oob` line of the country's history file.
//!
//! Ported from `src/hoi4_agent_tools/oob/facts.ts` and `write-operations.ts`, commit `4a5ff09d`.
//! The edit itself is `crate::oob`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use hoi4_engine::symbol_index::{RootKind, ScannedFile};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read, utf16_len, utf16_prefix};
use super::{flag, malformed, parse_request, plan_input, text};
use crate::oob::{self, Facts, Grid, Kind, OobWriteInput, Operation, ProvinceFact, SubUnitFact};
use crate::source::{Block, Decoded, Entry, Source, Value as Node, WriteResult, assignments, block_of, fail, scalar_of};

const PATTERNS: [&str; 8] = [
    "common/units/*.txt",
    "common/units/equipment/*.txt",
    "common/units/names_divisions/**/*.txt",
    "common/defines/*.lua",
    "map/definition.csv",
    "history/states/*.txt",
    "history/units/*.txt",
    "history/countries/*.txt",
];
const DIFF_BUDGET: usize = 8_000;
const WIRE_DIFF_BUDGET: usize = 3_000;
const MAX_PATHS: usize = 20;

const SPEC: Spec = Spec {
    operation_kind: "oob-changes",
    check_slug: "oob",
    noun: "oob files",
    preview_code: "OOB_WRITE_PREVIEW",
    applied_code: "OOB_WRITE_APPLIED",
    unchanged_code: "OOB_WRITE_UNCHANGED",
    blocked_code: "OOB_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

/// The files the game would load whose normalized relative path passes `matches`.
fn active<'a>(snapshot: &'a Snapshot, matches: impl Fn(&str) -> bool) -> Vec<&'a ScannedFile> {
    snapshot.index.files.iter().filter(|file| file.shadowed_by.is_none() && matches(&normalized(&file.relative))).collect()
}

/// `<directory><name>.txt` with no further folder.
fn directly_in(relative: &str, directory: &str) -> bool {
    relative.strip_prefix(directory).is_some_and(|name| !name.contains('/') && name.len() > 4 && name.ends_with(".txt"))
}

fn is_mod_file(file: &ScannedFile) -> bool {
    file.kind == RootKind::Mod && file.shadowed_by.is_none()
}

/// Runs `visit` on the parsed root of a scanned file.
fn with_root<T>(file: &ScannedFile, visit: impl FnOnce(&Block<'_>) -> T) -> WriteResult<T> {
    let content = read(file)?;
    let decoded = Decoded::new(&content.bytes);
    let source = Source::new(&decoded, &file.display);
    Ok(visit(&source.document.root))
}

/// The value of the first assignment of `key` that is a scalar.
fn first_scalar(block: &Block<'_>, key: &str) -> Option<String> {
    assignments(block, Some(key)).into_iter().find_map(|entry| scalar_of(entry).map(|value| value.into_owned()))
}

fn named_blocks<'b, 'a>(block: &'b Block<'a>, key: Option<&str>) -> Vec<(&'b Entry<'a>, &'b Block<'a>)> {
    assignments(block, key).into_iter().filter_map(|entry| block_of(entry).map(|inner| (entry, inner))).collect()
}

/// Every id the input names, by kind.
#[derive(Default)]
struct Mentioned {
    sub_units: BTreeSet<String>,
    equipment: BTreeSet<String>,
    air_equipment: BTreeSet<String>,
    provinces: BTreeSet<u32>,
    states: BTreeSet<String>,
}

fn mentioned(input: &OobWriteInput) -> Mentioned {
    let mut out = Mentioned::default();
    if let Some(template) = &input.template {
        out.sub_units.extend(template.regiments.iter().chain(&template.support).map(|slot| slot.unit.clone()));
    }
    if let Some(division) = &input.division {
        out.provinces.insert(division.location);
        out.equipment.extend(division.force_equipment_variants.iter().map(|entry| entry.equipment.clone()));
    }
    if let Some(fleet) = &input.fleet {
        out.provinces.insert(fleet.naval_base);
        for force in &fleet.task_forces {
            out.provinces.insert(force.location);
            for ship in &force.ships {
                out.sub_units.insert(ship.definition.clone());
                out.equipment.extend(ship.equipment.iter().map(|entry| entry.equipment.clone()));
            }
        }
    }
    if let Some(wings) = &input.air_wings {
        if !wings.location.is_empty() && wings.location.bytes().all(|byte| byte.is_ascii_digit()) {
            out.states.insert(wings.location.clone());
        }
        out.air_equipment.extend(wings.equipment.iter().map(|entry| entry.equipment.clone()));
    }
    out
}

fn sub_unit_facts(snapshot: &Snapshot, wanted: &BTreeSet<String>) -> WriteResult<BTreeMap<String, SubUnitFact>> {
    let mut found = BTreeMap::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    for file in active(snapshot, |relative| directly_in(relative, "common/units/")) {
        with_root(file, |root| {
            for (_, holder) in named_blocks(root, Some("sub_units")) {
                for (entry, unit) in named_blocks(holder, None) {
                    let id = entry.key.value.as_ref();
                    if !wanted.contains(id) {
                        continue;
                    }
                    let combat_width = first_scalar(unit, "combat_width").and_then(|width| width.trim().parse::<f64>().ok()).filter(|width| width.is_finite());
                    let support = first_scalar(unit, "group").as_deref() == Some("support");
                    found.insert(id.to_owned(), SubUnitFact { combat_width, support });
                }
            }
        })?;
    }
    Ok(found)
}

struct Equipment {
    archetype: Option<String>,
    parent: Option<String>,
    air: bool,
}

fn equipment_definitions(snapshot: &Snapshot) -> WriteResult<BTreeMap<String, Equipment>> {
    let mut definitions = BTreeMap::new();
    for file in active(snapshot, |relative| directly_in(relative, "common/units/equipment/")) {
        with_root(file, |root| {
            for (_, holder) in named_blocks(root, Some("equipments")) {
                for (entry, item) in named_blocks(holder, None) {
                    let definition = Equipment {
                        archetype: first_scalar(item, "archetype"),
                        parent: first_scalar(item, "parent"),
                        air: first_scalar(item, "air_range").is_some(),
                    };
                    definitions.insert(entry.key.value.to_string(), definition);
                }
            }
        })?;
    }
    Ok(definitions)
}

/// An equipment is an air equipment when it, its archetype or its parent has an air range.
fn is_air(definitions: &BTreeMap<String, Equipment>, id: &str, depth: u32) -> bool {
    let Some(definition) = definitions.get(id) else { return false };
    if depth > 8 {
        return false;
    }
    definition.air || [&definition.archetype, &definition.parent].into_iter().flatten().any(|next| next != id && is_air(definitions, next, depth + 1))
}

fn province_facts(snapshot: &Snapshot, wanted: &BTreeSet<u32>) -> WriteResult<BTreeMap<String, ProvinceFact>> {
    let mut found = BTreeMap::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let Some(file) = active(snapshot, |relative| relative == "map/definition.csv").first().copied() else { return Ok(found) };
    for line in read(file)?.bytes.split(|byte| *byte == b'\n') {
        // Latin-1, so no byte can fail to decode.
        let line: String = line.strip_suffix(b"\r").unwrap_or(line).iter().map(|byte| char::from(*byte)).collect();
        let cells: Vec<&str> = line.split(';').collect();
        let Some(id) = cells.first().and_then(|cell| cell.trim().parse::<u32>().ok()) else { continue };
        if !wanted.contains(&id) {
            continue;
        }
        let cell = |at: usize| cells.get(at).map(|cell| cell.trim()).unwrap_or_default();
        found.insert(id.to_string(), ProvinceFact { kind: cell(4).to_owned(), coastal: cell(5) == "true" });
    }
    Ok(found)
}

fn state_ids(snapshot: &Snapshot, wanted: &BTreeSet<String>) -> WriteResult<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    for file in active(snapshot, |relative| directly_in(relative, "history/states/")) {
        with_root(file, |root| {
            for (_, state) in named_blocks(root, Some("state")) {
                if let Some(id) = first_scalar(state, "id").filter(|id| wanted.contains(id)) {
                    found.insert(id);
                }
            }
        })?;
    }
    Ok(found)
}

fn name_groups(snapshot: &Snapshot) -> WriteResult<BTreeSet<String>> {
    let mut groups = BTreeSet::new();
    for file in active(snapshot, |relative| relative.starts_with("common/units/names_divisions/") && relative.ends_with(".txt")) {
        with_root(file, |root| groups.extend(named_blocks(root, None).into_iter().map(|(entry, _)| entry.key.value.to_string())))?;
    }
    Ok(groups)
}

/// The number of the first `<name> = <digits>` of a defines file.
fn define(text: &str, name: &str) -> Option<u32> {
    text.match_indices(name).find_map(|(at, _)| {
        let rest = text[at + name.len()..].trim_start().strip_prefix('=')?.trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// The grids of the regiments and of the support companies.
fn grids(snapshot: &Snapshot) -> WriteResult<(Grid, Grid)> {
    let mut values =
        [("MAX_DIVISION_BRIGADE_WIDTH", 5), ("MAX_DIVISION_BRIGADE_HEIGHT", 5), ("MAX_DIVISION_SUPPORT_WIDTH", 1), ("MAX_DIVISION_SUPPORT_HEIGHT", 5)];
    let mut files = active(snapshot, |relative| relative.strip_prefix("common/defines/").is_some_and(|name| !name.contains('/') && name.ends_with(".lua")));
    files.sort_by_key(|file| file.load_order);
    for file in files {
        let content = read(file)?;
        let text = String::from_utf8_lossy(&content.bytes);
        for (name, value) in &mut values {
            if let Some(found) = define(&text, name) {
                *value = found;
            }
        }
    }
    Ok((Grid { x: values[0].1, y: values[1].1 }, Grid { x: values[2].1, y: values[3].1 }))
}

fn oob_lines(block: &Block<'_>, stems: &mut Vec<String>) {
    for entry in assignments(block, None) {
        match &entry.value {
            Node::Scalar(scalar) => {
                if entry.key.value.eq_ignore_ascii_case("oob") {
                    stems.push(scalar.value.to_string());
                }
            }
            Node::Block(inner) => oob_lines(inner, stems),
        }
    }
}

fn template_names(file: &ScannedFile) -> WriteResult<Vec<String>> {
    with_root(file, |root| named_blocks(root, Some("division_template")).into_iter().filter_map(|(_, block)| first_scalar(block, "name")).collect())
}

fn uses_template(file: &ScannedFile, template: &str) -> WriteResult<bool> {
    with_root(file, |root| {
        named_blocks(root, Some("units")).into_iter().any(|(_, units)| {
            named_blocks(units, Some("division")).into_iter().any(|(_, division)| first_scalar(division, "division_template").as_deref() == Some(template))
        })
    })
}

/// What the mod and the game define for the ids the input names. `country_files` are the
/// `history/units` files the country's history loads, none when no country is named.
fn build_facts(snapshot: &Snapshot, input: &OobWriteInput, country: bool, path: &str, country_files: &[&ScannedFile]) -> WriteResult<Facts> {
    let wanted = mentioned(input);
    let definitions = equipment_definitions(snapshot)?;
    let others: Vec<&ScannedFile> = country_files.iter().copied().filter(|file| normalized(&file.relative) != normalized(path)).collect();
    let templates = if country {
        let mut names = BTreeSet::new();
        for file in &others {
            names.extend(template_names(file)?);
        }
        Some(names)
    } else {
        None
    };
    let target = input.target.as_deref().or_else(|| input.template.as_ref().map(|template| template.name.as_str()));
    let mut template_users = Vec::new();
    if input.operation == Operation::Remove
        && input.kind == Kind::DivisionTemplate
        && let Some(target) = target
    {
        for file in &others {
            if uses_template(file, target)? {
                template_users.push(file.relative.clone());
            }
        }
    }
    let (grid_regiments, grid_support) = grids(snapshot)?;
    Ok(Facts {
        sub_units: Some(sub_unit_facts(snapshot, &wanted.sub_units)?),
        equipment: Some(wanted.equipment.iter().filter(|id| definitions.contains_key(*id)).cloned().collect()),
        air_equipment: Some(wanted.air_equipment.iter().filter(|id| definitions.contains_key(*id) && is_air(&definitions, id, 0)).cloned().collect()),
        provinces: Some(province_facts(snapshot, &wanted.provinces)?),
        states: Some(state_ids(snapshot, &wanted.states)?),
        templates,
        division_names_groups: Some(name_groups(snapshot)?),
        template_users,
        grid_regiments: Some(grid_regiments),
        grid_support: Some(grid_support),
    })
}

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

/// The path of a new oob file: a `.txt` file directly under `history/units`.
fn new_path(file: &str) -> WriteResult<String> {
    let path = file.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
    let name = path.to_ascii_lowercase().strip_prefix("history/units/").and_then(|name| name.strip_suffix(".txt").map(str::to_owned));
    let valid = name.is_some_and(|name| !name.is_empty() && !name.chars().any(|c| "/\\:*?\"<>|".contains(c) || c.is_control()));
    if !valid || path.contains("..") {
        return fail(
            "OOB_WRITE_FILE_INVALID",
            format!("{file} is not a .txt file directly under history/units, so a new oob file cannot go there"),
            json!({ "file": file }),
        );
    }
    Ok(path)
}

fn target<'a>(snapshot: &'a Snapshot, arguments: &Map<String, Value>, own: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let files: Vec<&ScannedFile> = snapshot.mod_files(|relative| directly_in(&normalized(relative), "history/units/"));
    let adding = text(arguments, "operation") == Some("add");
    let listed = |files: &[&ScannedFile]| files.iter().take(MAX_PATHS).map(|file| file.relative.clone()).collect::<Vec<_>>();
    if let Some(wanted) = text(arguments, "file") {
        if let Some(found) = files.iter().find(|file| normalized(&file.relative) == normalized(wanted)) {
            if adding && flag(arguments, "createFile") {
                return fail("OOB_WRITE_FILE_EXISTS", format!("{} already exists; drop createFile", found.relative), json!({ "file": found.relative }));
            }
            return Ok(Target::File(found));
        }
        if !adding || !flag(arguments, "createFile") {
            let hint = if adding { "; pass createFile: true to create it" } else { "" };
            return fail(
                "OOB_WRITE_FILE_NOT_FOUND",
                format!("{wanted} is not a history/units file of the mod{hint}"),
                json!({ "file": wanted, "files": listed(&files) }),
            );
        }
        return Ok(Target::New(new_path(wanted)?));
    }
    let own_mod: Vec<&ScannedFile> = own.iter().copied().filter(|file| is_mod_file(file)).collect();
    let candidates = if own_mod.is_empty() { files } else { own_mod };
    if candidates.len() == 1 {
        return Ok(Target::File(candidates[0]));
    }
    let message = if candidates.is_empty() {
        "The mod has no history/units file; name a new one with file and createFile: true".to_owned()
    } else {
        format!("{} history/units files of the mod could hold the block; name one with file", candidates.len())
    };
    fail("OOB_WRITE_FILE_REQUIRED", message, json!({ "files": listed(&candidates) }))
}

fn cut(diff: &str, budget: usize) -> String {
    if utf16_len(diff) > budget { format!("{}\n", utf16_prefix(diff, budget)) } else { diff.to_owned() }
}

fn diff_of(before: Option<&[u8]>, after: &[u8], path: &str) -> String {
    let before = before.map(|bytes| Decoded::new(bytes).text).unwrap_or_default();
    let options = hoi4_artifacts::diff::TextDiffOptions { max_matrix_cells: None, context: Some(hoi4_artifacts::diff::DIFF_CONTEXT_LINES) };
    hoi4_artifacts::diff::unified_text_diff(&before, &Decoded::new(after).text, &format!("a/{path}"), &format!("b/{path}"), &options)
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let country = text(&arguments, "country").map(str::to_owned);
    let wire_oob = flag(&arguments, "wireOob");
    if wire_oob && (operation != "add" || country.is_none()) {
        let message = if country.is_none() { "wireOob needs the country tag whose history gets the oob line" } else { "wireOob goes with add only" };
        return fail("OOB_WRITE_INPUT_INVALID", message, json!({}));
    }
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let mut history: Option<&ScannedFile> = None;
    let mut own: Vec<&ScannedFile> = Vec::new();
    if let Some(tag) = &country {
        let prefix = format!("history/countries/{} - ", tag.to_lowercase());
        history = active(&snapshot, |relative| relative.starts_with(&prefix) && directly_in(relative, "history/countries/")).first().copied();
        let Some(found) = history else {
            return fail(
                "OOB_WRITE_COUNTRY_UNKNOWN",
                format!("No history/countries file of {tag} is defined, so its oob files and its oob line are not known"),
                json!({ "country": tag }),
            );
        };
        let mut stems = Vec::new();
        with_root(found, |root| oob_lines(root, &mut stems))?;
        let stems: HashSet<String> = stems.iter().map(|stem| stem.to_lowercase()).collect();
        own = active(&snapshot, |relative| {
            directly_in(relative, "history/units/")
                && relative.strip_prefix("history/units/").and_then(|name| name.strip_suffix(".txt")).is_some_and(|stem| stems.contains(stem))
        });
    }
    let (file, path) = match target(&snapshot, &arguments, &own)? {
        Target::File(file) => (Some(file), file.relative.clone()),
        Target::New(path) => (None, path),
    };
    let input: OobWriteInput =
        serde_json::from_value(plan_input(&arguments, &["operation", "kind", "target", "select", "template", "division", "fleet", "airWings"]))
            .map_err(|error| malformed("oob", error))?;
    let facts = build_facts(&snapshot, &input, country.is_some(), &path, &own)?;
    let before = match file {
        Some(file) => Some(read(file)?.bytes),
        None => None,
    };
    let plan = match &before {
        Some(bytes) => oob::plan_oob_write(bytes, &path, &input, &facts)?,
        None => oob::plan_new_oob_file(&path, &input, &facts)?,
    };
    // The country history change of `wireOob`: its path, its bytes before and after, and what
    // the answer says about it.
    let mut wired = Value::Null;
    let mut wired_path: Option<String> = None;
    let mut wired_change: Option<Change> = None;
    if wire_oob && let Some(history) = history {
        if !is_mod_file(history) {
            return fail(
                "OOB_WRITE_COUNTRY_NOT_IN_MOD",
                format!("{} belongs to the game, not the mod; override it in the mod first, then wire the oob line", history.relative),
                json!({ "path": history.relative }),
            );
        }
        let name = path.rsplit('/').next().unwrap_or(&path);
        let stem = name.rfind('.').filter(|at| *at > 0).map_or(name, |at| &name[..at]);
        let content = read(history)?;
        let wire = oob::plan_wire_oob(&content.bytes, &history.relative, stem)?;
        let diff = diff_of(Some(&content.bytes), &wire.bytes, &history.relative);
        wired = json!({ "path": history.relative, "previousOob": wire.previous, "diff": cut(&diff, WIRE_DIFF_BUDGET) });
        wired_path = Some(history.relative.clone());
        if wire.edit.is_some() {
            wired_change = Some(Change { path: history.relative.clone(), before: Some(content.bytes), after: wire.bytes, delete: false });
        }
    }
    let answer = plan.to_json();
    let diagnostics: Vec<Diagnostic> =
        plan.warnings.iter().map(|(code, message)| Diagnostic::new(code, Severity::Warning, Category::Reference, message.clone())).collect();
    let diff = diff_of(before.as_deref(), &plan.bytes, &plan.path);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("kind".into(), json!(plan.kind.name()));
    data.insert("id".into(), json!(plan.id));
    data.insert("path".into(), json!(plan.path));
    data.insert("diff".into(), json!(cut(&diff, DIFF_BUDGET)));
    data.insert("diffTruncated".into(), json!(utf16_len(&diff) > DIFF_BUDGET));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("template".into(), answer["template"].clone());
    data.insert("wired".into(), wired);
    data.insert("warnings".into(), answer["warnings"].clone());
    let unchanged = before.as_deref() == Some(plan.bytes.as_slice()) && wired_change.is_none();
    let mut proposed = vec![plan.path.clone()];
    proposed.extend(wired_path);
    let mut changes = vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }];
    changes.extend(wired_change);
    let prepared = Prepared {
        unchanged,
        proposed,
        summary: format!("{} {} {}", plan.operation.name(), plan.kind.name(), plan.id),
        operation_data: json!({ "id": plan.id, "kind": plan.kind.name() }),
        operation_id: format!("oob-{}", plan.operation.name()),
        changes,
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
