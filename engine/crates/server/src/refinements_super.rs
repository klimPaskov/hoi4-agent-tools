//! The `superRefine` checks of the tool input schemas, ported one by one (see
//! [`crate::refinements`] for the ids). Each function names the schema file it ports, under
//! `src/hoi4_agent_tools/schemas/`, commit b55a8aad. A check sees the value its schema parsed, so
//! defaults are already applied.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::Value;

use crate::refinements::{Refinement, issue_at, truthy};
use crate::zod::Issue;

fn has(value: &Value, key: &str) -> bool {
    value.get(key).is_some()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `focus-requests.ts`, `focusInspectRequestSchema`.
fn focus_inspect(value: &Value, issues: &mut Vec<Issue>) {
    let mode = text(value, "mode").unwrap_or("national");
    if mode == "national" && has(value, "paletteId") {
        issues.push(issue_at("paletteId is only valid in continuous mode", &["paletteId"]));
    }
    if mode == "continuous" && has(value, "treeId") {
        issues.push(issue_at("treeId is only valid in national mode", &["treeId"]));
    }
    if mode == "continuous" {
        for field in ["previous", "laneSpacing", "nodeSpacing", "scenario"] {
            if has(value, field) {
                issues.push(issue_at(format!("{field} is only valid in national mode"), &[field]));
            }
        }
    }
    if has(value, "previous") && !has(value, "treeId") {
        issues.push(issue_at("previous requires treeId so it applies to exactly one tree", &["previous"]));
    }
    if has(value, "scenario") && !has(value, "treeId") {
        issues.push(issue_at("scenario requires treeId so it applies to exactly one tree", &["scenario"]));
    }
}

/// `focus-requests.ts`, `focusRenderRequestSchema`.
fn focus_render(value: &Value, issues: &mut Vec<Issue>) {
    let mode = text(value, "mode").unwrap_or("national");
    if value.get("png") == Some(&Value::Bool(false)) && !items(value, "cropFocusIds").is_empty() {
        issues.push(issue_at("cropFocusIds produce PNG crops; omit png or set it to true", &["cropFocusIds"]));
    }
    let invalid: &[&str] = if mode == "national" {
        &["paletteId", "columns"]
    } else {
        &["treeId", "horizontalSpacing", "verticalSpacing", "reviewScale", "cropFocusIds", "cropBranchIds", "inline"]
    };
    for field in invalid {
        if has(value, field) {
            issues.push(issue_at(format!("{field} is not valid in {mode} mode"), &[field]));
        }
    }
    if mode == "continuous" && value.get("padding").and_then(Value::as_f64).is_some_and(|padding| padding < 24.0) {
        issues.push(issue_at("continuous focus padding must be at least 24 pixels", &["padding"]));
    }
}

/// `analysis.ts`, `impactInspectRequestSchema`.
fn impact_inspect(value: &Value, issues: &mut Vec<Issue>) {
    if items(value, "symbols").is_empty() && items(value, "changedFiles").is_empty() && !has(value, "proposedSources") {
        issues.push(issue_at("Impact inspection requires a symbol, changed file, or proposed source", &[]));
    }
}

/// `analysis.ts`, `decisionInspectRequestSchema`.
fn decision_inspect(value: &Value, issues: &mut Vec<Issue>) {
    let mut ids = BTreeSet::new();
    for (index, scenario) in items(value, "scenarios").iter().enumerate() {
        let id = scenario.get("id").map(Value::to_string).unwrap_or_default();
        if ids.contains(&id) {
            issues.push(issue_at("Scenario IDs must be unique", &["scenarios", &index.to_string(), "id"]));
        }
        ids.insert(id);
    }
    let mode = text(value, "mode").unwrap_or("inventory");
    if mode == "inventory" {
        if has(value, "proposedSources") {
            issues.push(issue_at("Inventory mode does not accept proposed sources", &["proposedSources"]));
        }
        return;
    }
    if !has(value, "id") {
        issues.push(issue_at("Decision inspection requires an identifier", &["id"]));
    }
    if items(value, "scenarios").is_empty() {
        issues.push(issue_at("Decision inspection requires declared scenarios", &["scenarios"]));
    }
    if mode == "compare" && !has(value, "proposedSources") {
        issues.push(issue_at("Decision comparison requires proposed sources", &["proposedSources"]));
    }
    if mode == "inspect" && has(value, "proposedSources") {
        issues.push(issue_at("Use compare mode for proposed sources", &["proposedSources"]));
    }
}

/// `compat.ts`, `compatCheckRequestSchema`.
fn compat_check(value: &Value, issues: &mut Vec<Issue>) {
    let mode = text(value, "mode");
    if mode == Some("mod") && !has(value, "other") {
        issues.push(issue_at("mode mod needs other", &["other"]));
    }
    if mode == Some("patch") && has(value, "other") {
        issues.push(issue_at("other belongs to mode mod", &["other"]));
    }
    if mode == Some("mod") && (has(value, "from") || has(value, "to")) {
        issues.push(issue_at("from and to belong to mode patch", &[if has(value, "from") { "from" } else { "to" }]));
    }
}

/// `country-write.ts`, `countryWriteRequestSchema`.
fn country_write(value: &Value, issues: &mut Vec<Issue>) {
    let operation = text(value, "operation");
    if operation == Some("add") {
        for (field, message) in [
            ("name", "add needs the country name"),
            ("graphicalCulture", "add needs both graphical cultures"),
            ("color", "add needs the map colour"),
            ("history", "add needs the history"),
        ] {
            if !has(value, field) {
                issues.push(issue_at(message, &[field]));
            }
        }
    }
    if operation == Some("remove") {
        for field in ["name", "adjective", "definition", "ideologyNames", "graphicalCulture", "color", "colorUi", "history", "bookmark"] {
            if has(value, field) {
                issues.push(issue_at(format!("remove takes no {field}"), &[field]));
            }
        }
    }
    if operation != Some("add") && value.get("bookmark").is_some_and(|bookmark| has(bookmark, "create")) {
        issues.push(issue_at("only add creates a bookmark", &["bookmark"]));
    }
    if operation != Some("add") && has(value, "tagFile") {
        issues.push(issue_at("only add chooses the tag file; update and remove find it", &["tagFile"]));
    }
}

fn localisation_line() -> &'static fancy_regex::Regex {
    static PATTERN: OnceLock<fancy_regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        fancy_regex::Regex::new(r#"^\s*([A-Za-z0-9_.-]+):[0-9]*\s*"[^\n\r\u{2028}\u{2029}]*"\s*$"#).expect("the localisation line pattern compiles")
    })
}

/// `localisation-write.ts`, `localisationWriteRequestSchema`.
fn localisation_write(value: &Value, issues: &mut Vec<Issue>) {
    let misplaced = |field: &str| issue_at(format!("{field} belongs to the other mode"), &[field]);
    if text(value, "mode") == Some("add") {
        match value.get("entries").and_then(Value::as_array) {
            None => issues.push(issue_at("mode add needs entries", &["entries"])),
            Some(entries) => {
                let mut seen = BTreeSet::new();
                for (index, entry) in entries.iter().enumerate() {
                    let key = text(entry, "key").unwrap_or_default();
                    let position = index.to_string();
                    if seen.contains(key) {
                        issues.push(issue_at(format!("{key} appears twice in entries"), &["entries", &position, "key"]));
                    }
                    seen.insert(key);
                    let line = text(entry, "text").and_then(|line| localisation_line().captures(line).ok().flatten());
                    if line.and_then(|captures| captures.get(1)).is_some_and(|found| found.as_str() == key) {
                        issues.push(issue_at(
                            format!("text is a whole localisation line; pass only what is between the quotes of {key}"),
                            &["entries", &position, "text"],
                        ));
                    }
                }
            }
        }
        if has(value, "paths") {
            issues.push(misplaced("paths"));
        }
    } else {
        if has(value, "entries") {
            issues.push(misplaced("entries"));
        }
        if has(value, "file") {
            issues.push(misplaced("file"));
        }
        if truthy(value.get("replace")) {
            issues.push(misplaced("replace"));
        }
    }
}

/// `script-validation.ts`, `scriptValidateRequestSchema`.
fn script_validate(value: &Value, issues: &mut Vec<Issue>) {
    let closure = value.get("closure") == Some(&Value::Bool(true));
    let modes = usize::from(has(value, "source")) + usize::from(has(value, "path")) + usize::from(closure);
    if modes != 1 {
        issues.push(issue_at("Provide either source with kind and scope, a mod file path, or closure: true for the whole mod", &["source"]));
    }
    let shaped = has(value, "kind") || has(value, "scope") || !items(value, "bindings").is_empty();
    if closure && shaped {
        issues.push(issue_at("A closure check covers the whole mod and takes no kind, scope or bindings", &["closure"]));
    }
    if has(value, "source") && !has(value, "scope") {
        issues.push(issue_at("A snippet check requires a scope, such as country or state", &["scope"]));
    }
    if has(value, "path") && shaped {
        issues.push(issue_at("A file check infers kinds and scopes from the file structure", &["path"]));
    }
}

/// `modder-tools.ts`, `explainErrorRequestSchema`.
fn explain_error(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "line") == has(value, "lines") {
        issues.push(issue_at("Provide either line or lines", &["line"]));
    }
}

/// `reference.ts`, `sourceLookupRequestSchema`.
fn source_lookup(value: &Value, issues: &mut Vec<Issue>) {
    let locating = has(value, "path") || has(value, "line");
    if locating == has(value, "symbol") {
        issues.push(issue_at("Provide either symbol, or path and line to locate a source position", &["symbol"]));
    }
    if locating && (!has(value, "path") || !has(value, "line")) {
        issues.push(issue_at("Locating a source position requires both path and line", &["line"]));
    }
    if !locating && has(value, "column") {
        issues.push(issue_at("column applies only with path and line", &["column"]));
    }
    if locating
        && (has(value, "keyPath")
            || text(value, "view") == Some("structure")
            || has(value, "fromLine")
            || has(value, "fromColumn")
            || has(value, "expectedRevision"))
    {
        issues.push(issue_at("Navigation options apply to a symbol lookup; locate first, then pass its keyPath", &["path"]));
    }
}

/// `helper-expansion.ts`, `validateHelperExpansionMode`.
fn helper_expansion_mode(value: &Value, issues: &mut Vec<Issue>) {
    if text(value, "mode") != Some("helper_expansion") {
        if has(value, "helperExpansion") {
            issues.push(issue_at("helperExpansion requires helper_expansion mode", &["helperExpansion"]));
        }
        return;
    }
    for (field, _) in value.as_object().into_iter().flatten() {
        if !matches!(field.as_str(), "workspaceId" | "mode" | "helperExpansion" | "refresh") {
            issues.push(issue_at("Use helperExpansion rootIds and bounds in helper_expansion mode", &[field]));
        }
    }
}

fn mode_fields(value: &Value, issues: &mut Vec<Issue>, inspect_only: &[&str], compare_only: &[&str]) -> bool {
    let compare = text(value, "mode") == Some("compare");
    for field in if compare { inspect_only } else { compare_only } {
        if has(value, field) {
            let message = if compare { format!("{field} is not used by mode compare") } else { format!("{field} is used only by mode compare") };
            issues.push(issue_at(message, &[field]));
        }
    }
    compare
}

/// `event.ts`, `validateEventInspectToolRequest`.
fn event_inspect(value: &Value, issues: &mut Vec<Issue>) {
    let compare = mode_fields(
        value,
        issues,
        &["from", "to", "direction", "maxDepth", "maxNodes", "maxEdges", "expandHelpers", "stateSubject", "impactSubject", "helperExpansion"],
        &["before", "after", "proposedSources", "maxChainNodes", "render", "maxRenderNodes"],
    );
    if compare {
        if has(value, "after") && has(value, "proposedSources") {
            issues.push(issue_at("after and proposedSources are mutually exclusive", &["after"]));
        }
        if has(value, "maxChainNodes") && !has(value, "selector") {
            issues.push(issue_at("maxChainNodes requires selector", &["maxChainNodes"]));
        }
        return;
    }
    helper_expansion_mode(value, issues);
    let mode = text(value, "mode");
    if mode == Some("trace") && !has(value, "selector") {
        issues.push(issue_at("Trace requires selector", &["selector"]));
    }
    if mode == Some("explain_path") && (!has(value, "from") || !has(value, "to")) {
        issues.push(issue_at("Path explanation requires from and to", &[if has(value, "from") { "to" } else { "from" }]));
    }
    if mode == Some("impact") && !has(value, "impactSubject") {
        issues.push(issue_at("Impact analysis requires impactSubject", &["impactSubject"]));
    }
}

/// `technology.ts`, `validateTechnologyInspectToolRequest`.
fn tech_inspect(value: &Value, issues: &mut Vec<Issue>) {
    let compare = mode_fields(
        value,
        issues,
        &[
            "folderId",
            "technologyId",
            "categoryId",
            "targetKind",
            "targetId",
            "direction",
            "maxDepth",
            "maxNodes",
            "includeSubTechnologies",
            "classifications",
            "codes",
            "impact",
            "helperExpansion",
        ],
        &["before", "after", "proposedSources", "render", "maxRenderNodes"],
    );
    if compare {
        if has(value, "after") && has(value, "proposedSources") {
            issues.push(issue_at("after conflicts with proposedSources", &["after"]));
        }
        return;
    }
    helper_expansion_mode(value, issues);
    let mode = text(value, "mode").unwrap_or_default();
    if (mode == "trace" || mode == "explain") && !has(value, "technologyId") {
        issues.push(issue_at(format!("{mode} requires technologyId"), &["technologyId"]));
    }
    if mode == "impact" && !has(value, "impact") {
        issues.push(issue_at("Impact mode requires impact", &["impact"]));
    }
}

/// `technology.ts`, the impact entry of `technologyInspectRequestSchema`.
fn tech_inspect_impact(value: &Value, issues: &mut Vec<Issue>) {
    if text(value, "operation") == Some("rename") && !has(value, "replacementId") {
        issues.push(issue_at("Rename requires replacementId", &["replacementId"]));
    }
}

/// `technology.ts`, `validateTechnologyRenderRequest`.
fn tech_render(value: &Value, issues: &mut Vec<Issue>) {
    if text(value, "view") == Some("folder") && !has(value, "folderId") {
        issues.push(issue_at("Folder view requires folderId", &["folderId"]));
    }
}

/// `mcp/tools/analysis.ts`, the `hoi4.scenario_test` input.
fn scenario_test(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "suite") == has(value, "suitePath") {
        issues.push(issue_at("Specify exactly one inline suite or suitePath", &[]));
    }
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn has_duplicates<'a>(values: impl Iterator<Item = &'a Value>) -> bool {
    let mut seen: Vec<&Value> = Vec::new();
    for value in values {
        if seen.contains(&value) {
            return true;
        }
        seen.push(value);
    }
    false
}

/// `probability-requests.ts`, `probabilityInspectRequestSchema`.
fn probability_inspect(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "source") && has(value, "customPoolManifest") {
        issues.push(issue_at("Provide either source or customPoolManifest", &[]));
    }
    let adapter = text(value, "adapter");
    if has(value, "customPoolManifest") && adapter.is_some_and(|adapter| adapter != "custom_weighted_pool") {
        issues.push(issue_at("customPoolManifest requires adapter custom_weighted_pool", &["adapter"]));
    }
    if !has(value, "source") && !has(value, "customPoolManifest") && items(value, "candidatePool").is_empty() && has(value, "adapter") {
        issues.push(issue_at("Name what to inspect: source.path, source.identifier, or candidatePool IDs such as a decision or event ID", &["source"]));
    }
}

/// `probability.ts`, `distributionSchema`.
fn probability_distribution(value: &Value, issues: &mut Vec<Issue>) {
    let kind = text(value, "kind").unwrap_or_default();
    let (min, max, mode) = (number(value, "min"), number(value, "max"), number(value, "mode"));
    if matches!(kind, "uniform" | "triangular") && !matches!((min, max), (Some(min), Some(max)) if min <= max) {
        issues.push(issue_at(format!("{kind} requires min <= max"), &[]));
    }
    if kind == "triangular" && !matches!((mode, min, max), (Some(mode), Some(min), Some(max)) if mode >= min && mode <= max) {
        issues.push(issue_at("triangular mode must be inside min and max", &[]));
    }
    if matches!(kind, "normal" | "lognormal") && (!has(value, "mean") || !has(value, "stddev")) {
        issues.push(issue_at(format!("{kind} requires mean and stddev"), &[]));
    }
    if matches!(kind, "categorical" | "empirical") && !has(value, "values") {
        issues.push(issue_at(format!("{kind} requires values"), &[]));
    }
    let probabilities = value.get("probabilities").and_then(Value::as_array);
    if let (Some(probabilities), Some(values)) = (probabilities, value.get("values").and_then(Value::as_array))
        && probabilities.len() != values.len()
    {
        issues.push(issue_at("probabilities must match values length", &[]));
    }
    if let Some(probabilities) = probabilities {
        let sum = probabilities.iter().filter_map(Value::as_f64).fold(0.0, |sum, value| sum + value);
        if (sum - 1.0).abs() > 1e-9 {
            issues.push(issue_at("probabilities must sum to one", &[]));
        }
    }
}

/// `probability.ts`, `uncertainInputSchema`.
fn probability_uncertain_input(value: &Value, issues: &mut Vec<Issue>) {
    let variants = ["range", "alternatives", "distribution", "unresolved"].iter().filter(|key| has(value, key)).count();
    if variants != 1 {
        issues.push(issue_at("Each uncertain input requires exactly one range, alternatives, distribution, or unresolved marker", &[]));
    }
    if let Some(range) = value.get("range")
        && let (Some(min), Some(max)) = (number(range, "min"), number(range, "max"))
        && min > max
    {
        issues.push(issue_at("Range min must not exceed max", &["range"]));
    }
}

/// `probability.ts`, the filter of `probabilityScopePoolSchema`.
fn probability_scope_pool_filter(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "inlineClausewitz") == has(value, "scriptedTrigger") {
        issues.push(issue_at("Scope-pool filter requires exactly one inlineClausewitz or scriptedTrigger", &[]));
    }
}

/// `probability.ts`, `probabilityScopePoolSchema`.
fn probability_scope_pool(value: &Value, issues: &mut Vec<Issue>) {
    if has_duplicates(items(value, "candidates").iter().filter_map(|candidate| candidate.get("id"))) {
        issues.push(issue_at("Scope-pool candidate IDs must be unique", &["candidates"]));
    }
}

/// `probability.ts`, `probabilityScenarioSchema`.
fn probability_scenario(value: &Value, issues: &mut Vec<Issue>) {
    if has_duplicates(items(value, "scopePools").iter().filter_map(|pool| pool.get("id"))) {
        issues.push(issue_at("Scope-pool IDs must be unique within a scenario", &["scopePools"]));
    }
    let paths: Vec<&Value> = items(value, "uncertainInputs").iter().filter_map(|input| input.get("path")).collect();
    if has_duplicates(paths.iter().copied()) {
        issues.push(issue_at("Uncertain input paths must be unique within a scenario", &["uncertainInputs"]));
    }
    for (index, correlation) in items(value, "correlations").iter().enumerate() {
        let position = index.to_string();
        let (left, right) = (correlation.get("left"), correlation.get("right"));
        if !left.is_some_and(|left| paths.contains(&left)) || !right.is_some_and(|right| paths.contains(&right)) {
            issues.push(issue_at("Correlation endpoints must name uncertain inputs in this scenario", &["correlations", &position]));
        }
        if left == right {
            issues.push(issue_at("Self-correlation is implicit and must not be declared", &["correlations", &position]));
        }
    }
}

/// `probability.ts`, `probabilityAcceptanceBandSchema`.
fn probability_acceptance_band(value: &Value, issues: &mut Vec<Issue>) {
    let (min, max) = (number(value, "min"), number(value, "max"));
    if min.is_none() && max.is_none() {
        issues.push(issue_at("Acceptance band requires min, max, or both", &[]));
    }
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        issues.push(issue_at("Acceptance band min must not exceed max", &[]));
    }
    let metric = text(value, "metric").unwrap_or_default();
    let outside = |bound: Option<f64>| bound.is_some_and(|bound| !(0.0..=1.0).contains(&bound));
    if matches!(metric, "conditional_probability" | "cumulative_chance") && (outside(min) || outside(max)) {
        issues.push(issue_at(format!("{metric} acceptance bounds must be between zero and one"), &[]));
    }
}

/// `probability.ts`, `probabilitySourceSelectorSchema`.
fn probability_source(value: &Value, issues: &mut Vec<Issue>) {
    if !has(value, "snapshotPath") {
        return;
    }
    if !has(value, "path") || !has(value, "expectedSourceHash") {
        issues.push(issue_at("snapshotPath requires the logical source path and expectedSourceHash of the frozen bytes", &[]));
    }
    if has(value, "inlineClausewitz") || has(value, "virtualPatch") {
        issues.push(issue_at("snapshotPath cannot be combined with inline source or a virtual patch", &[]));
    }
    if let Some(path) = value.get("path")
        && !path.as_str().is_some_and(crate::refinements::workspace_relative_path)
    {
        issues.push(issue_at("Snapshot logical source path must be workspace-relative", &["path"]));
    }
}

/// `probability.ts`, `customWeightedPoolManifestSchema`.
fn probability_manifest(value: &Value, issues: &mut Vec<Issue>) {
    let candidates = items(value, "candidates");
    if has_duplicates(candidates.iter().filter_map(|candidate| candidate.get("id"))) {
        issues.push(issue_at("Candidate IDs must be unique", &["candidates"]));
    }
    if let Some(selection) = value.get("selection")
        && let (Some(min), Some(max)) = (number(selection, "timerMinDays"), number(selection, "timerMaxDays"))
        && min > max
    {
        issues.push(issue_at("timerMinDays must not exceed timerMaxDays", &["selection"]));
    }
    let ids: Vec<&str> = candidates.iter().filter_map(|candidate| text(candidate, "id")).collect();
    let categories: Vec<&str> = candidates.iter().filter_map(|candidate| text(candidate, "category")).collect();
    let state = value.get("state").and_then(Value::as_object);
    let mut check = |target: &str, path: Vec<String>| {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        if target == "selected.candidate" || target == "selection" {
            return;
        }
        if let Some(name) = target.strip_prefix("state.") {
            if !state.is_some_and(|state| state.contains_key(name)) {
                issues.push(issue_at(format!("Transition target {target} is not declared in state"), &path));
            }
            return;
        }
        if target.starts_with("candidate.") {
            if !target.split('.').nth(1).is_some_and(|id| ids.contains(&id)) {
                issues.push(issue_at(format!("Transition target {target} names an unknown candidate"), &path));
            }
            return;
        }
        if let Some(category) = target.strip_prefix("category.") {
            if !categories.contains(&category) {
                issues.push(issue_at(format!("Transition target {target} names an unknown category"), &path));
            }
            return;
        }
        if target.starts_with("selection.") {
            return;
        }
        issues.push(issue_at(format!("Transition target {target} is outside declared pool state"), &path));
    };
    for (index, recovery) in items(value, "recovery").iter().enumerate() {
        check(text(recovery, "target").unwrap_or_default(), vec!["recovery".into(), index.to_string(), "target".into()]);
    }
    for (transition_index, transition) in items(value, "transitions").iter().enumerate() {
        for (action_index, action) in items(transition, "actions").iter().enumerate() {
            check(
                text(action, "target").unwrap_or_default(),
                vec!["transitions".into(), transition_index.to_string(), "actions".into(), action_index.to_string(), "target".into()],
            );
        }
    }
}

/// `gui-requests.ts`, `guiInspectRequestSchema`.
fn gui_inspect(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "windowName") != has(value, "scenario") {
        issues.push(issue_at("windowName and scenario must be provided together", &[]));
    }
    if has(value, "relatedScenarios") && !has(value, "scenario") {
        issues.push(issue_at("relatedScenarios requires a window scenario", &["relatedScenarios"]));
    }
    if has(value, "generatedScenarios") && !has(value, "scenario") {
        issues.push(issue_at("generatedScenarios requires a window scenario", &["generatedScenarios"]));
    }
}

/// `gui-requests.ts`, `guiRewriteRequestSchema`.
fn gui_rewrite(value: &Value, issues: &mut Vec<Issue>) {
    let mode = text(value, "mode");
    if mode == Some("source") && !has(value, "source") {
        issues.push(issue_at("source is required in source mode", &[]));
    }
    if mode == Some("helpers") && !has(value, "helper") {
        issues.push(issue_at("helper is required in helpers mode", &[]));
    }
    if mode == Some("patches") && (!has(value, "patches") || !has(value, "expectedSourceHash")) {
        issues.push(issue_at("patches and expectedSourceHash are required in patches mode", &[]));
    }
    if mode == Some("source") && has(value, "helper") {
        issues.push(issue_at("helper is forbidden in source mode", &[]));
    }
    if mode == Some("helpers") && has(value, "source") {
        issues.push(issue_at("source is forbidden in helpers mode", &[]));
    }
    if mode != Some("patches") && (has(value, "patches") || has(value, "expectedSourceHash")) {
        issues.push(issue_at("patch fields are accepted only in patches mode", &[]));
    }
    if mode == Some("patches") && (has(value, "source") || has(value, "helper") || has(value, "additionalFiles")) {
        issues.push(issue_at("source, helper, and additionalFiles are forbidden in patches mode", &[]));
    }
}

const MAP_SELECTED_PIXEL_LIMIT: f64 = 1_000_000.0;
const MAP_MASK_CELL_LIMIT: f64 = 20_000_000.0;
const RENDER_MAX_DIMENSION: f64 = 16_384.0;
const RENDER_MAX_PIXELS: f64 = 50_331_648.0;

/// `core/render-budget.ts`, `renderDimensionViolation`: `code: message`.
fn render_dimension_violation(width: f64, height: f64, label: &str, maximum_pixels: f64) -> Option<String> {
    let safe = |value: f64| value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0;
    let maximum_pixels = maximum_pixels.min(RENDER_MAX_PIXELS);
    let js = crate::zod::js_number;
    if !safe(width) || !safe(height) || width <= 0.0 || height <= 0.0 {
        return Some(format!("RENDER_DIMENSIONS_BLOCKED: {label} dimensions must be positive safe integers"));
    }
    if width > RENDER_MAX_DIMENSION || height > RENDER_MAX_DIMENSION {
        return Some(format!("RENDER_DIMENSIONS_BLOCKED: {label} dimensions {}x{} exceed the fixed dimension ceiling", js(width), js(height)));
    }
    if height > (maximum_pixels / width).floor() {
        return Some(format!("RENDER_PIXELS_BLOCKED: {label} area {}x{} exceeds the fixed per-artifact pixel ceiling", js(width), js(height)));
    }
    None
}

/// `map-requests.ts`, `mapInspectRequestSchema`.
fn map_inspect(value: &Value, issues: &mut Vec<Issue>) {
    if has(value, "look") && text(value, "layer") != Some("look") {
        issues.push(issue_at("look options belong to layer \"look\"", &["look"]));
    }
    if has(value, "tile") && has(value, "area") {
        issues.push(issue_at("Choose tile or area, not both", &["area"]));
    }
    let view = ["layer", "overlays", "scale", "tile", "area", "look"].iter().any(|field| has(value, field));
    let quality = truthy(value.get("quality"));
    let lookup_only = truthy(value.get("lookupOnly"));
    if has(value, "qualityScope") && !quality {
        issues.push(issue_at("qualityScope limits the quality measurement; set quality: true", &["qualityScope"]));
    }
    if quality && (view || lookup_only) {
        let message = if view {
            "quality belongs to full inspection; request the border-quality overlay for a rendered view"
        } else {
            "quality needs full inspection; remove lookupOnly"
        };
        issues.push(issue_at(message, &["quality"]));
    }
    let lands = truthy(value.get("lands"));
    if lands && (view || lookup_only) {
        let message = if view {
            "lands belongs to full inspection; request a rendered view in a separate call"
        } else {
            "lands needs full inspection; remove lookupOnly"
        };
        issues.push(issue_at(message, &["lands"]));
    }
    if has(value, "landOptions") && !lands {
        issues.push(issue_at("landOptions needs lands: true", &["landOptions"]));
    }
    if !view {
        return;
    }
    for field in ["provinceIds", "stateIds", "regionIds", "query", "coordinates", "allocationRequests"] {
        if let Some(found) = value.get(field)
            && !found.as_array().is_some_and(Vec::is_empty)
        {
            issues.push(issue_at(format!("{field} is a lookup; request a rendered view (layer, overlays, tile, area, scale) in a separate call"), &[field]));
        }
    }
}

/// `core/configuration.ts`, `relativeRootPathSchema`.
fn configuration_relative_path(value: &Value, issues: &mut Vec<Issue>) {
    let normalized = value.as_str().unwrap_or_default().replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.contains([':', '*', '?', '[', ']', '{', '}', '!', '\0'])
        || normalized.split('/').any(|segment| segment == "..")
    {
        issues.push(issue_at("Workspace source roots must be safe relative paths", &[]));
    }
}

/// `core/configuration.ts`, `workspaceRegistrationSchema`.
fn configuration_workspace(value: &Value, issues: &mut Vec<Issue>) {
    if !items(value, "dependencyRoots").is_empty() && !items(value, "dependencies").is_empty() {
        issues.push(issue_at("Use dependencyRoots or structured dependencies, not both", &["dependencies"]));
    }
}

/// `core/configuration.ts`, the `http` object.
fn configuration_http(value: &Value, issues: &mut Vec<Issue>) {
    let tokens = items(value, "tokens");
    if has(value, "oauth") && !tokens.is_empty() {
        issues.push(issue_at("OAuth and static bearer tokens are mutually exclusive deployment modes", &["tokens"]));
    }
    let mut token_principals = BTreeSet::new();
    let mut environments = BTreeSet::new();
    for (index, token) in tokens.iter().enumerate() {
        let index = index.to_string();
        if !token_principals.insert(text(token, "principal")) {
            issues.push(issue_at("Static-token principals must be unique", &["tokens", &index, "principal"]));
        }
        if !environments.insert(text(token, "tokenEnv")) {
            issues.push(issue_at("Static-token environment names must be unique", &["tokens", &index, "tokenEnv"]));
        }
    }
    let mut oauth_principals = BTreeSet::new();
    for (index, principal) in items(value, "principals").iter().enumerate() {
        let index = index.to_string();
        let name = text(principal, "principal");
        if !oauth_principals.insert(name) {
            issues.push(issue_at("OAuth principals must be unique", &["principals", &index, "principal"]));
        }
        if token_principals.contains(&name) {
            issues.push(issue_at("Static-token and OAuth principal namespaces must be disjoint", &["principals", &index, "principal"]));
        }
    }
}

/// `core/configuration.ts`, `serverConfigurationSchema`.
fn configuration(value: &Value, issues: &mut Vec<Issue>) {
    let has_mod = items(value, "workspaces").iter().any(|workspace| text(workspace, "kind") == Some("mod"));
    if (!items(value, "modRoots").is_empty() || has_mod) && !has(value, "serverStateRoot") {
        issues.push(issue_at("Writable mod workspaces require a separate private server state root", &["serverStateRoot"]));
    }
    let above = |value: &Value, left: &str, right: &str| matches!((number(value, left), number(value, right)), (Some(left), Some(right)) if left > right);
    if above(value, "scanMaxFileBytes", "scanMaxBytes") {
        issues.push(issue_at("Per-file scan bytes cannot exceed the aggregate scan-byte ceiling", &["scanMaxFileBytes"]));
    }
    if above(value, "artifactMaxSingleBytes", "artifactMaxBytes") {
        issues.push(issue_at("Per-artifact bytes cannot exceed the aggregate artifact-byte ceiling", &["artifactMaxSingleBytes"]));
    }
    let http = &value["http"];
    if above(http, "maxSessionEventBytes", "maxEventStoreBytes") {
        issues.push(issue_at("Per-session event bytes cannot exceed the global event-store ceiling", &["http", "maxSessionEventBytes"]));
    }
    if above(http, "headersTimeoutMs", "requestTimeoutMs") {
        issues.push(issue_at("HTTP header timeout cannot exceed the complete-request timeout", &["http", "headersTimeoutMs"]));
    }
    if number(http, "keepAliveTimeoutMs") >= number(http, "headersTimeoutMs") {
        issues.push(issue_at("HTTP keep-alive timeout must be shorter than the header timeout", &["http", "keepAliveTimeoutMs"]));
    }
}

/// `map.ts`, `naturalLandOptionsSchema`.
fn map_land_options(value: &Value, issues: &mut Vec<Issue>) {
    if value.get("terrainClasses").and_then(Value::as_object).is_some_and(|classes| classes.len() > 64) {
        issues.push(issue_at("terrainClasses names at most 64 categories", &["terrainClasses"]));
    }
    let minimum = number(value, "minBasinProvinces").or_else(|| number(value, "minProvinces")).unwrap_or(6.0);
    if number(value, "maxBasinProvinces").is_some_and(|maximum| maximum < 2.0 * minimum) {
        issues.push(issue_at("maxBasinProvinces must be at least twice minBasinProvinces", &["maxBasinProvinces"]));
    }
}

/// `map.ts`, the rectangle selection.
fn map_rectangle(value: &Value, issues: &mut Vec<Issue>) {
    if number(value, "width").unwrap_or(0.0) * number(value, "height").unwrap_or(0.0) > MAP_SELECTED_PIXEL_LIMIT {
        issues.push(issue_at("Rectangle selects more than 1000000 pixels", &["width"]));
    }
}

/// `map.ts`, the raster-mask selection.
fn map_mask(value: &Value, issues: &mut Vec<Issue>) {
    let (width, height) = (number(value, "width").unwrap_or(0.0), number(value, "height").unwrap_or(0.0));
    if let Some(violation) = render_dimension_violation(width, height, "map operation mask", MAP_MASK_CELL_LIMIT) {
        issues.push(issue_at(violation, &["width"]));
    }
    if number(value, "selectedPixelCount").is_some_and(|count| count > width * height) {
        issues.push(issue_at("Selected-pixel count cannot exceed raster-mask area", &["selectedPixelCount"]));
    }
}

/// `reference-sheets.ts`, `referenceSheetsDocumentSchema`.
fn map_reference_sheets(value: &Value, issues: &mut Vec<Issue>) {
    let mut seen: Vec<&Value> = Vec::new();
    for (index, sheet) in items(value, "sheets").iter().enumerate() {
        let id = sheet.get("id").unwrap_or(&Value::Null);
        if seen.contains(&id) {
            let shown = id.as_str().map(str::to_owned).unwrap_or_else(|| id.to_string());
            issues.push(issue_at(format!("Duplicate sheet id {shown}"), &["sheets", &index.to_string(), "id"]));
        }
        seen.push(id);
    }
}

/// `map.ts`, `workspaceCountriesSchema`.
fn map_countries(value: &Value, issues: &mut Vec<Issue>) {
    let mut seen: Vec<&str> = Vec::new();
    for (index, realm) in items(value, "realms").iter().enumerate() {
        let tag = text(realm, "tag").unwrap_or_default();
        if seen.contains(&tag) {
            issues.push(issue_at(format!("Country {tag} is listed twice"), &["realms", &index.to_string(), "tag"]));
        }
        seen.push(tag);
    }
}

/// `map.ts`, the `renumber_map_entity` operation.
fn map_renumber(value: &Value, issues: &mut Vec<Issue>) {
    if text(value, "entity") != Some("province") && (number(value, "fromId") == Some(0.0) || number(value, "toId") == Some(0.0)) {
        issues.push(issue_at("State and strategic-region IDs must be positive", &["fromId"]));
    }
}

/// JavaScript `string.length`: UTF-16 code units.
fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `focus.ts`, the lane groups of `focusTreePlanSchema`.
fn focus_lane_group(value: &Value, issues: &mut Vec<Issue>) {
    if let (Some(minimum), Some(maximum)) = (number(value, "minimumX"), number(value, "maximumX"))
        && minimum > maximum
    {
        issues.push(issue_at("minimumX must be less than or equal to maximumX", &["minimumX"]));
    }
}

/// `focus-requests.ts`, `focusRewriteRequestSchema`.
fn focus_rewrite(value: &Value, issues: &mut Vec<Issue>, validator: &crate::zod::Validator) {
    let layout = text(value, "layoutMode");
    if layout != Some("compact") {
        for field in ["compactFocusIds", "pinnedFocusIds", "symmetryGroups"] {
            if has(value, field) {
                issues.push(issue_at(format!("{field} requires compact layout mode"), &[field]));
            }
        }
    }
    if let Some(placement) = value.get("placement") {
        if layout == Some("compact") {
            issues.push(issue_at("placement requires authored or engine layout mode", &["placement"]));
        }
        if layout == Some("authored") && !has(value, "plan") {
            issues.push(issue_at("placement in authored layout mode requires a plan that adds the focuses", &["placement"]));
        }
        let focus_ids = items(placement, "focusIds");
        if let Some(anchor) = placement.get("anchorId")
            && !focus_ids.contains(anchor)
        {
            issues.push(issue_at("placement.anchorId must be one of placement.focusIds", &["placement", "anchorId"]));
        }
        if has_duplicates(focus_ids.iter()) {
            issues.push(issue_at("placement.focusIds must not repeat a focus", &["placement", "focusIds"]));
        }
    }
    let mode = text(value, "mode").unwrap_or("national");
    let schema = if mode == "continuous" { "schema:focus_plan.continuous" } else { "schema:focus_plan.national" };
    if let Some(plan) = value.get("plan")
        && validator.safe_parse(schema, plan).is_err()
    {
        issues.push(issue_at(format!("plan must be a {mode} focus plan"), &["plan"]));
    }
    if mode == "continuous" {
        if !has(value, "plan") {
            issues.push(issue_at("plan is required in continuous mode", &["plan"]));
        }
        if has(value, "treeId") {
            issues.push(issue_at("treeId is only valid in national mode", &["treeId"]));
        }
        if layout != Some("authored") {
            let shown = layout.map_or_else(|| "undefined".to_owned(), str::to_owned);
            issues.push(issue_at(format!("{shown} layout mode is only valid in national mode"), &["layoutMode"]));
        }
        if has(value, "placement") {
            issues.push(issue_at("placement is only valid in national mode", &["placement"]));
        }
        for field in ["horizontalSpacing", "verticalSpacing", "padding", "reviewScale"] {
            if has(value, field) {
                issues.push(issue_at(format!("{field} is only valid for national focus review renders"), &[field]));
            }
        }
    } else {
        if !has(value, "plan") && layout == Some("authored") {
            issues.push(issue_at("plan is required unless layoutMode is compact or engine", &["plan"]));
        }
        if !has(value, "plan") && !has(value, "treeId") {
            issues.push(issue_at("treeId is required for plan-free compact or engine layout", &["treeId"]));
        }
        if !has(value, "plan") && truthy(value.get("createIfMissing")) {
            issues.push(issue_at("plan-free compact or engine layout requires an existing focus source", &["createIfMissing"]));
        }
        if let (Some(plan), Some(tree)) = (value.get("plan"), value.get("treeId"))
            && let Some(id) = plan.as_object().and_then(|plan| plan.get("id"))
            && id != tree
        {
            issues.push(issue_at("treeId must match the supplied national focus plan", &["treeId"]));
        }
    }
}

/// `probability-requests.ts`, `probabilityAnalyzeRequestSchema`.
fn probability_analyze(value: &Value, issues: &mut Vec<Issue>, validator: &crate::zod::Validator) {
    let Some(analysis) = text(value, "analysis") else { return };
    let mut rest = value.clone();
    if let Some(fields) = rest.as_object_mut() {
        fields.remove("analysis");
    }
    if let Err(found) = validator.safe_parse(&format!("schema:probability_analyze.{analysis}"), &rest) {
        for issue in found {
            let message = if issue.code == "unrecognized_keys" { format!("{} (not used by analysis {analysis})", issue.message) } else { issue.message };
            issues.push(Issue::custom(message, issue.path));
        }
    }
}

/// `probability-requests.ts`, `probabilityCompareRequestSchema`.
fn probability_compare(value: &Value, issues: &mut Vec<Issue>) {
    let source = has(value, "before") || has(value, "after");
    let manifest = has(value, "beforeManifest") || has(value, "afterManifest");
    if source == manifest {
        issues.push(issue_at("Compare either before/after sources or beforeManifest/afterManifest", &[]));
    }
    if source && (!has(value, "before") || !has(value, "after")) {
        issues.push(issue_at("Source comparison requires before and after", &[]));
    }
    if manifest && (!has(value, "beforeManifest") || !has(value, "afterManifest")) {
        issues.push(issue_at("Custom-pool comparison requires beforeManifest and afterManifest", &[]));
    }
    if manifest && text(value, "adapter").is_some_and(|adapter| adapter != "custom_weighted_pool") {
        issues.push(issue_at("Manifest comparison requires adapter custom_weighted_pool", &["adapter"]));
    }
}

/// `scenarios.ts`, `scenarioSuiteSchema`.
fn scenario_suite(value: &Value, issues: &mut Vec<Issue>) {
    let mut seen: Vec<&Value> = Vec::new();
    for (index, case) in items(value, "cases").iter().enumerate() {
        let id = case.get("id").unwrap_or(&Value::Null);
        if seen.contains(&id) {
            issues.push(issue_at("Suite case ids must be unique", &["cases", &index.to_string(), "id"]));
        }
        seen.push(id);
    }
}

/// `gui/helpers.ts`, `GuiHelperStateVariantSchema`.
fn gui_state_variant(value: &Value, issues: &mut Vec<Issue>) {
    let changes = ["frame", "sprite", "text", "font"].iter().any(|field| has(value, field))
        || value.get("attributes").and_then(Value::as_object).is_some_and(|attributes| !attributes.is_empty());
    if !changes {
        issues.push(issue_at("A GUI helper state variant must change a frame, sprite, text, font, or attribute", &[]));
    }
}

/// `gui/scenario.ts`, `GuiPreviewResolutionSchema`.
fn gui_preview_resolution(value: &Value, issues: &mut Vec<Issue>) {
    if let Some(violation) = render_dimension_violation(
        number(value, "width").unwrap_or(f64::NAN),
        number(value, "height").unwrap_or(f64::NAN),
        "GUI preview resolution",
        RENDER_MAX_PIXELS,
    ) {
        issues.push(issue_at(violation, &[]));
    }
}

/// `gui-requests.ts`, `guiResolutionSchema`.
fn gui_matrix_resolution(value: &Value, issues: &mut Vec<Issue>) {
    if let Some(violation) = render_dimension_violation(
        number(value, "width").unwrap_or(f64::NAN),
        number(value, "height").unwrap_or(f64::NAN),
        "GUI matrix resolution",
        RENDER_MAX_PIXELS,
    ) {
        issues.push(issue_at(violation, &[]));
    }
}

const GUI_SCENARIO_MAX_LIST_KEYS: usize = 256;
const GUI_SCENARIO_MAX_ROWS: usize = 10_000;
const GUI_SCENARIO_MAX_KEYS: usize = 100_000;
const GUI_SCENARIO_MAX_STRING_CHARACTERS: usize = 1_000_000;

/// `gui/scenario.ts`, `GuiPreviewScenarioBodySchema`.
fn gui_scenario(value: &Value, issues: &mut Vec<Issue>) {
    let lists = value.get("lists").and_then(Value::as_object);
    if lists.is_some_and(|lists| lists.len() > GUI_SCENARIO_MAX_LIST_KEYS) {
        issues.push(issue_at(format!("GUI_SCENARIO_LIST_KEYS_BLOCKED: scenario lists exceed {GUI_SCENARIO_MAX_LIST_KEYS} keys"), &["lists"]));
    }
    let rows: usize = lists.into_iter().flatten().map(|(_, rows)| rows.as_array().map_or(0, Vec::len)).sum();
    if rows > GUI_SCENARIO_MAX_ROWS {
        issues.push(issue_at(format!("GUI_SCENARIO_ROWS_BLOCKED: scenario lists exceed {GUI_SCENARIO_MAX_ROWS} aggregate rows"), &["lists"]));
    }
    let (mut keys, mut characters) = (0usize, 0usize);
    let mut pending = vec![value];
    while let Some(next) = pending.pop() {
        match next {
            Value::String(text) => characters += js_length(text),
            Value::Array(entries) => pending.extend(entries.iter().rev()),
            Value::Object(fields) => {
                for (key, nested) in fields {
                    keys += 1;
                    characters += js_length(key);
                    pending.push(nested);
                }
            }
            _ => {}
        }
    }
    if keys > GUI_SCENARIO_MAX_KEYS {
        issues.push(issue_at(format!("GUI_SCENARIO_KEYS_BLOCKED: scenario exceeds {GUI_SCENARIO_MAX_KEYS} aggregate keys"), &[]));
    }
    if characters > GUI_SCENARIO_MAX_STRING_CHARACTERS {
        issues.push(issue_at(format!("GUI_SCENARIO_STRINGS_BLOCKED: scenario exceeds {GUI_SCENARIO_MAX_STRING_CHARACTERS} aggregate string characters"), &[]));
    }
}

/// `gui/scenario.ts`, `GuiGeneratedScenarioOptionsSchema`.
fn gui_generated_options(value: &Value, issues: &mut Vec<Issue>) {
    let below = |high: &str, low: &str| matches!((number(value, high), number(value, low)), (Some(high), Some(low)) if high < low);
    if below("numericMaximum", "numericMinimum") {
        issues.push(issue_at("numericMaximum must be greater than or equal to numericMinimum", &["numericMaximum"]));
    }
    if below("listRowsMaximum", "listRowsMinimum") {
        issues.push(issue_at("listRowsMaximum must be greater than or equal to listRowsMinimum", &["listRowsMaximum"]));
    }
}

const RENDER_MAX_AGGREGATE_PIXELS: f64 = 67_108_864.0;

/// `core/render-budget.ts`, `RenderBudget.reserve`: the `code: message` it throws.
fn reserve(reserved: &mut f64, width: f64, height: f64, label: &str) -> Result<(), String> {
    if let Some(violation) = render_dimension_violation(width, height, label, RENDER_MAX_PIXELS) {
        return Err(violation);
    }
    let pixels = width * height;
    if pixels > RENDER_MAX_AGGREGATE_PIXELS - *reserved {
        return Err(format!("RENDER_AGGREGATE_BLOCKED: {label} exceeds the fixed aggregate render budget for one request"));
    }
    *reserved += pixels;
    Ok(())
}

/// `gui-requests.ts`, the render budget of `guiRenderRequestSchema`.
fn gui_render(value: &Value, issues: &mut Vec<Issue>) {
    let budget = || -> Result<(), String> {
        let mut reserved = 0.0;
        let resolution = value.get("scenario").and_then(|scenario| scenario.get("resolution")).unwrap_or(&Value::Null);
        let (width, height) = (number(resolution, "width").unwrap_or(f64::NAN), number(resolution, "height").unwrap_or(f64::NAN));
        let states = value.get("states").and_then(Value::as_array).map(Vec::len);
        let state_count = states.unwrap_or(14);
        for _ in 0..9 + state_count {
            reserve(&mut reserved, width, height, "GUI request variant")?;
        }
        let defaults = [(1280.0, 720.0), (1920.0, 1080.0), (2560.0, 1440.0), (1920.0, 1080.0)];
        let resolutions = value.get("resolutions").and_then(Value::as_array);
        match resolutions {
            Some(resolutions) => {
                for entry in resolutions {
                    reserve(&mut reserved, number(entry, "width").unwrap_or(f64::NAN), number(entry, "height").unwrap_or(f64::NAN), "GUI resolution variant")?;
                }
            }
            None => {
                for (width, height) in defaults {
                    reserve(&mut reserved, width, height, "GUI resolution variant")?;
                }
            }
        }
        let generated = value.get("generatedScenarios");
        let generated_count = match generated {
            Some(options) if options.get("enabled") == Some(&Value::Bool(false)) => 0.0,
            Some(options) => number(options, "count").unwrap_or(1.0),
            None => 1.0,
        };
        let related = items(value, "relatedScenarios").len() as f64;
        let placeholder = generated.and_then(|options| options.get("preservePlaceholder")) != Some(&Value::Bool(false));
        let scenario_count = if generated_count == 0.0 { 1.0 + related } else { generated_count + if placeholder { 1.0 } else { 0.0 } + related };
        let gallery = |count: f64| {
            let columns = count.clamp(1.0, 3.0);
            let rows = (count / columns).ceil().max(1.0);
            (columns * 420.0, 46.0 + rows * 280.0)
        };
        let (width, height) = gallery(state_count as f64);
        reserve(&mut reserved, width, height, "GUI state gallery")?;
        let (width, height) = gallery(resolutions.map_or(4, Vec::len) as f64);
        reserve(&mut reserved, width, height, "GUI resolution gallery")?;
        let mut scenario_reserved = 0.0;
        let (width, height) = gallery(scenario_count);
        reserve(&mut scenario_reserved, width, height, "GUI scripted scenario gallery")?;
        Ok(())
    };
    if let Err(message) = budget() {
        issues.push(issue_at(message, &[]));
    }
}

/// `gui/scenario.ts`, `assertGuiScenarioInputBudget`: the message of the error it throws. A
/// parsed JSON value has no repeated or cyclic objects, so the graph check never fires.
fn gui_scenario_input_budget(input: &Value) -> Result<(), String> {
    let Value::Object(fields) = input else { return Ok(()) };
    if let Some(Value::Object(lists)) = fields.get("lists") {
        if lists.len() > GUI_SCENARIO_MAX_LIST_KEYS {
            return Err("GUI preview scenario exceeds the fixed list-key ceiling".to_owned());
        }
        let mut rows = 0usize;
        for value in lists.values() {
            let Value::Array(value) = value else { continue };
            if value.len() > GUI_SCENARIO_MAX_ROWS - rows {
                return Err("GUI preview scenario exceeds the fixed aggregate row ceiling".to_owned());
            }
            rows += value.len();
        }
    }
    let strings = "GUI preview scenario exceeds the fixed aggregate string ceiling";
    let (mut keys, mut characters) = (0usize, 0usize);
    let mut pending = vec![input];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => {
                let length = js_length(text);
                if length > GUI_SCENARIO_MAX_STRING_CHARACTERS - characters {
                    return Err(strings.to_owned());
                }
                characters += length;
            }
            Value::Array(entries) => pending.extend(entries.iter().rev()),
            Value::Object(fields) => {
                for (key, nested) in fields {
                    if keys >= GUI_SCENARIO_MAX_KEYS {
                        return Err("GUI preview scenario exceeds the fixed aggregate key ceiling".to_owned());
                    }
                    keys += 1;
                    let length = js_length(key);
                    if length > GUI_SCENARIO_MAX_STRING_CHARACTERS - characters {
                        return Err(strings.to_owned());
                    }
                    characters += length;
                    pending.push(nested);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

const GUI_HELPER_MAX_DEPTH: usize = 128;
const GUI_HELPER_MAX_NODES: usize = 10_000;
const GUI_HELPER_MAX_TEMPLATES: usize = 1_024;

/// `gui/helpers.ts`, `assertGuiHelperInputBudget`: the message of the error it throws.
fn gui_helper_input_budget(input: &Value) -> Result<(), String> {
    if input.get("templates").and_then(Value::as_array).is_some_and(|templates| templates.len() > GUI_HELPER_MAX_TEMPLATES) {
        return Err("GUI helper input exceeds the fixed template ceiling".to_owned());
    }
    let mut pending: Vec<(&Value, usize)> = Vec::new();
    if input.is_object() || input.is_array() {
        if let Some(root) = input.get("root") {
            pending.push((root, 1));
        }
        for template in input.get("templates").and_then(Value::as_array).into_iter().flatten() {
            if let Some(root) = template.as_object().and_then(|template| template.get("root")) {
                pending.push((root, 1));
            }
        }
    }
    let mut nodes = 0usize;
    while let Some((value, depth)) = pending.pop() {
        if !(value.is_object() || value.is_array()) {
            continue;
        }
        nodes += 1;
        if nodes > GUI_HELPER_MAX_NODES {
            return Err("GUI helper input exceeds the fixed source-node ceiling".to_owned());
        }
        if depth > GUI_HELPER_MAX_DEPTH {
            return Err("GUI helper input exceeds the fixed source nesting ceiling".to_owned());
        }
        let Some(Value::Array(children)) = value.get("children") else { continue };
        for child in children.iter().rev() {
            pending.push((child, depth + 1));
        }
    }
    Ok(())
}

/// The ported throwing transforms.
pub fn lookup_assert(id: &str) -> Option<Refinement> {
    match id {
        "transform:dec195fce1124e88" => Some(Refinement::Assert(gui_scenario_input_budget)),
        "transform:25e102b09b0e579f" => Some(Refinement::Assert(gui_helper_input_budget)),
        _ => None,
    }
}

/// The ported `superRefine` of an id, when it is ported.
pub fn lookup(id: &str) -> Option<Refinement> {
    use Refinement::{SuperRefine, SuperRefineNested};
    Some(match id {
        "superRefine@hoi4.focus_inspect#check0" => SuperRefine(focus_inspect),
        "superRefine@hoi4.focus_render#check0" => SuperRefine(focus_render),
        "superRefine@hoi4.impact_inspect#check0" => SuperRefine(impact_inspect),
        "superRefine@hoi4.decision_inspect#check0" => SuperRefine(decision_inspect),
        "superRefine@hoi4.compat_check#check0" => SuperRefine(compat_check),
        "superRefine@hoi4.country_write#check0" => SuperRefine(country_write),
        "superRefine@hoi4.localisation_write#check0" => SuperRefine(localisation_write),
        "superRefine@hoi4.script_validate#check0" => SuperRefine(script_validate),
        "superRefine@hoi4.explain_error#check0" => SuperRefine(explain_error),
        "superRefine@hoi4.source_lookup#check0" => SuperRefine(source_lookup),
        "superRefine@hoi4.event_inspect#check0" => SuperRefine(event_inspect),
        "superRefine@hoi4.tech_inspect#check0" => SuperRefine(tech_inspect),
        "superRefine@hoi4.tech_inspect.impact>out#check0" => SuperRefine(tech_inspect_impact),
        "superRefine@hoi4.tech_render#check0" => SuperRefine(tech_render),
        "superRefine@hoi4.scenario_test#check0" => SuperRefine(scenario_test),
        "superRefine@hoi4.probability_inspect#check0" => SuperRefine(probability_inspect),
        "superRefine@hoi4.probability_inspect.source>out#check0" => SuperRefine(probability_source),
        "superRefine@hoi4.probability_inspect.customPoolManifest>out#check0" => SuperRefine(probability_manifest),
        "superRefine@hoi4.probability_inspect.scenarioSet>out.scenarios[]#check0" => SuperRefine(probability_scenario),
        "superRefine@hoi4.probability_inspect.scenarioSet>out.scenarios[].scopePools[]#check0" => SuperRefine(probability_scope_pool),
        "superRefine@hoi4.probability_inspect.scenarioSet>out.scenarios[].scopePools[].filter#check0" => SuperRefine(probability_scope_pool_filter),
        "superRefine@hoi4.probability_inspect.scenarioSet>out.scenarios[].uncertainInputs[]#check0" => SuperRefine(probability_uncertain_input),
        "superRefine@hoi4.probability_inspect.scenarioSet>out.scenarios[].uncertainInputs[].distribution#check0" => SuperRefine(probability_distribution),
        "superRefine@hoi4.probability_inspect.acceptanceBands>out[]#check0" => SuperRefine(probability_acceptance_band),
        "superRefine@hoi4.gui_inspect#check0" => SuperRefine(gui_inspect),
        "superRefine@hoi4.gui_rewrite#check0" => SuperRefine(gui_rewrite),
        "superRefine@hoi4.map_inspect#check0" => SuperRefine(map_inspect),
        "superRefine@hoi4.map_inspect.landOptions#check0" => SuperRefine(map_land_options),
        "superRefine@hoi4.map_rewrite.operations[]>out|10.geometry|1#check0" => SuperRefine(map_rectangle),
        "superRefine@hoi4.map_rewrite.operations[]>out|10.geometry|2#check0" => SuperRefine(map_mask),
        "superRefine@hoi4.map_rewrite.operations[]>out|16.reference.sheets#check0" => SuperRefine(map_reference_sheets),
        "superRefine@hoi4.map_rewrite.operations[]>out|16.countries|1#check0" => SuperRefine(map_countries),
        "superRefine@hoi4.map_rewrite.operations[]>out|21#check0" => SuperRefine(map_renumber),
        "superRefine@hoi4.focus_rewrite#check0" => SuperRefineNested(focus_rewrite),
        "superRefine@hoi4.focus_rewrite.plan>out|0.laneGroups[]#check0" => SuperRefine(focus_lane_group),
        "superRefine@hoi4.probability_analyze#check0" => SuperRefineNested(probability_analyze),
        "superRefine@schema:probability_analyze.compare#check0" => SuperRefine(probability_compare),
        "superRefine@hoi4.scenario_test.suite>out#check0" => SuperRefine(scenario_suite),
        "superRefine@hoi4.gui_inspect.generatedScenarios>out#check0" => SuperRefine(gui_generated_options),
        "superRefine@hoi4.gui_inspect.scenario>out>out#check0" => SuperRefine(gui_scenario),
        "superRefine@hoi4.gui_inspect.scenario>out>out.resolution#check0" => SuperRefine(gui_preview_resolution),
        "superRefine@hoi4.gui_render#check0" => SuperRefine(gui_render),
        "superRefine@hoi4.gui_render.resolutions[]#check0" => SuperRefine(gui_matrix_resolution),
        "superRefine@hoi4.gui_rewrite.helper>out>out.templates[].root.stateVariants[]#check0" => SuperRefine(gui_state_variant),
        "superRefine@schema:configuration.workspaces[].dependencies[].replacePaths[]#check2" => SuperRefine(configuration_relative_path),
        "superRefine@schema:configuration.workspaces[]#check0" => SuperRefine(configuration_workspace),
        "superRefine@schema:configuration.http#check0" => SuperRefine(configuration_http),
        "superRefine@schema:configuration#check0" => SuperRefine(configuration),
        _ => return lookup_assert(id),
    })
}
