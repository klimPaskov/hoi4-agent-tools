//! `tool.mechanic_test`: source-backed, read-only declared mechanic scenario tests.
//!
//! Ported from `src/hoi4_agent_tools/mechanic/service.ts` (`runMechanicCase`,
//! `MechanicAnalyzer.test`), `mechanic/source.ts` (`selectMechanicSource`,
//! `scriptedEffectSources`) and `mechanic/assertions.ts` (`evaluateMechanicAssertions`), commit
//! `ef3d2215`.

use std::collections::{BTreeMap, HashMap};

use hoi4_conditions::corpus::{Corpus, TextStore};
use hoi4_conditions::model::{ScenarioScalar, ScenarioValue, TriState};
use hoi4_core::canonical::{canonical_json, compare_code_units, hash_canonical};
use hoi4_core::files::ScannedFile;
use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_decision::{CostKind, Field, SnapshotFacts, inspect_decision_cost};
use hoi4_engine::symbol_index::SymbolKind;
use hoi4_engine::symbol_index::reader::{Assignment, Value as Node};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::artifact::{Report, analysis_source_evidence, publish_report};
use crate::impact::tool_version;
use crate::interpreter::{Held, Interpreter, Source, State, copy_block, numeric, to_json};
use crate::model::validate_mechanic_case;
use crate::snapshot::Snapshot;
use crate::wire::{Outcome, ServiceError, ServiceResult, answer, read_call};

fn root() -> String {
    "ROOT".to_string()
}

#[derive(Clone, Debug, Deserialize)]
pub struct Path {
    #[serde(default = "root")]
    pub scope: String,
    pub key: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Assertion {
    Equals {
        id: String,
        path: Path,
        expected: Value,
    },
    EndState {
        id: String,
        path: Path,
        expected: Value,
    },
    Conservation {
        id: String,
        paths: Vec<Path>,
        #[serde(default)]
        tolerance: f64,
    },
    ArrayAlignment {
        id: String,
        paths: Vec<Path>,
    },
    Affordability {
        id: String,
        balance: Path,
        cost: f64,
    },
    SinglePayment {
        id: String,
        balance: Path,
        cost: f64,
    },
    RepeatedSetup {
        id: String,
        first_step: usize,
        second_step: usize,
    },
    ExclusiveFlags {
        id: String,
        #[serde(default = "root")]
        scope: String,
        flags: Vec<String>,
    },
    Cleanup {
        id: String,
        #[serde(default = "root")]
        scope: String,
        #[serde(default)]
        flags: Vec<String>,
        #[serde(default)]
        targets: Vec<String>,
    },
}

impl Assertion {
    fn id(&self) -> &str {
        match self {
            Assertion::Equals { id, .. }
            | Assertion::EndState { id, .. }
            | Assertion::Conservation { id, .. }
            | Assertion::ArrayAlignment { id, .. }
            | Assertion::Affordability { id, .. }
            | Assertion::SinglePayment { id, .. }
            | Assertion::RepeatedSetup { id, .. }
            | Assertion::ExclusiveFlags { id, .. }
            | Assertion::Cleanup { id, .. } => id,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Assertion::Equals { .. } => "equals",
            Assertion::EndState { .. } => "end_state",
            Assertion::Conservation { .. } => "conservation",
            Assertion::ArrayAlignment { .. } => "array_alignment",
            Assertion::Affordability { .. } => "affordability",
            Assertion::SinglePayment { .. } => "single_payment",
            Assertion::RepeatedSetup { .. } => "repeated_setup",
            Assertion::ExclusiveFlags { .. } => "exclusive_flags",
            Assertion::Cleanup { .. } => "cleanup",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AssertionResult {
    pub id: String,
    pub kind: &'static str,
    pub status: &'static str,
    pub observed: Option<Value>,
    pub reason: Option<String>,
}

impl AssertionResult {
    pub fn to_value(&self) -> Value {
        let mut value = serde_json::Map::new();
        value.insert("id".into(), json!(self.id));
        value.insert("kind".into(), json!(self.kind));
        value.insert("status".into(), json!(self.status));
        if let Some(observed) = &self.observed {
            value.insert("observed".into(), observed.clone());
        }
        if let Some(reason) = &self.reason {
            value.insert("reason".into(), json!(reason));
        }
        Value::Object(value)
    }
}

fn result(assertion: &Assertion, status: &'static str, observed: Option<Value>, reason: Option<&str>) -> AssertionResult {
    AssertionResult { id: assertion.id().to_string(), kind: assertion.kind(), status, observed, reason: reason.map(str::to_string) }
}

fn scalar_equals(found: &ScenarioValue, expected: &Value) -> bool {
    match (found, expected) {
        (ScenarioValue::Scalar(ScenarioScalar::Null), Value::Null) => true,
        (ScenarioValue::Scalar(ScenarioScalar::Bool(left)), Value::Bool(right)) => left == right,
        (ScenarioValue::Scalar(ScenarioScalar::Number(left)), Value::Number(right)) => Some(*left) == right.as_f64(),
        (ScenarioValue::Scalar(ScenarioScalar::Text(left)), Value::String(right)) => left == right,
        _ => false,
    }
}

fn number_at(state: &State, path: &Path) -> Option<f64> {
    match state.value(&path.key, &path.scope) {
        Some(ScenarioValue::Scalar(ScenarioScalar::Number(number))) if number.is_finite() => Some(*number),
        _ => None,
    }
}

fn flags_of<'s>(state: &'s State, scope: &str) -> Option<&'s Vec<String>> {
    match scope {
        "GLOBAL" => state.scenario.global_flags.as_ref(),
        "ROOT" => state.scenario.flags.as_ref(),
        other => state.scenario.scopes.as_ref()?.get(other)?.flags.as_ref(),
    }
}

/// `evaluateMechanicAssertions`.
pub fn evaluate_assertions(
    assertions: &[Assertion],
    before: &State,
    after: &State,
    checkpoints: &[State],
    trace: &[crate::interpreter::Trace],
) -> Vec<AssertionResult> {
    assertions
        .iter()
        .map(|assertion| {
            if before.unknown.contains("*") || after.unknown.contains("*") {
                return result(assertion, "unresolved", None, Some("An unsupported effect may write this state"));
            }
            match assertion {
                Assertion::Equals { path, expected, .. } | Assertion::EndState { path, expected, .. } => match after.value(&path.key, &path.scope) {
                    None => result(assertion, "unresolved", None, Some("End-state value is unknown")),
                    Some(found) => result(assertion, if scalar_equals(found, expected) { "passed" } else { "failed" }, Some(to_json(found)), None),
                },
                Assertion::Conservation { paths, tolerance, .. } => {
                    let starting: Vec<Option<f64>> = paths.iter().map(|path| number_at(before, path)).collect();
                    let ending: Vec<Option<f64>> = paths.iter().map(|path| number_at(after, path)).collect();
                    if starting.iter().chain(ending.iter()).any(Option::is_none) {
                        return result(assertion, "unresolved", None, Some("Conserved values must be declared numbers"));
                    }
                    let initial: f64 = starting.iter().flatten().sum();
                    let last: f64 = ending.iter().flatten().sum();
                    result(
                        assertion,
                        if (initial - last).abs() <= *tolerance { "passed" } else { "failed" },
                        Some(json!({ "initial": initial, "final": last, "difference": last - initial })),
                        None,
                    )
                }
                Assertion::ArrayAlignment { paths, .. } => {
                    let arrays: Vec<Option<&Vec<ScenarioScalar>>> = paths
                        .iter()
                        .map(|path| match after.value(&path.key, &path.scope) {
                            Some(ScenarioValue::List(items)) => Some(items),
                            _ => None,
                        })
                        .collect();
                    if arrays.iter().any(Option::is_none) {
                        return result(assertion, "unresolved", None, Some("All aligned values must be declared arrays"));
                    }
                    let lengths: Vec<usize> = arrays.iter().flatten().map(|array| array.len()).collect();
                    result(assertion, if lengths.iter().all(|length| *length == lengths[0]) { "passed" } else { "failed" }, Some(json!(lengths)), None)
                }
                Assertion::Affordability { balance, cost, .. } => match number_at(before, balance) {
                    None => result(assertion, "unresolved", None, Some("Starting balance is unknown")),
                    Some(available) => {
                        result(assertion, if available >= *cost { "passed" } else { "failed" }, Some(json!({ "available": available, "cost": cost })), None)
                    }
                },
                Assertion::SinglePayment { balance, cost, .. } => {
                    let starting = number_at(before, balance);
                    let ending = number_at(after, balance);
                    let reductions: Vec<f64> = trace
                        .iter()
                        .filter_map(|step| {
                            if step.status == "applied" && step.scope == balance.scope && step.target.as_deref() == Some(balance.key.as_str()) {
                                let (before, after) = (step.before.as_ref()?.as_f64()?, step.after.as_ref()?.as_f64()?);
                                (before > after).then_some(before - after)
                            } else {
                                None
                            }
                        })
                        .collect();
                    match (starting, ending) {
                        (Some(starting), Some(ending)) => result(
                            assertion,
                            if reductions.len() == 1 && reductions[0] == *cost && starting - ending == *cost { "passed" } else { "failed" },
                            Some(json!({ "paid": starting - ending, "expected": cost, "deductions": reductions })),
                            None,
                        ),
                        _ => result(assertion, "unresolved", None, Some("Payment balance is unknown")),
                    }
                }
                Assertion::RepeatedSetup { first_step, second_step, .. } => match (checkpoints.get(*first_step), checkpoints.get(*second_step)) {
                    (Some(first), Some(second)) if first.unknown.is_empty() && second.unknown.is_empty() => result(
                        assertion,
                        if canonical_json(&first.scenario_json()) == canonical_json(&second.scenario_json()) { "passed" } else { "failed" },
                        Some(json!({ "firstStep": first_step, "secondStep": second_step })),
                        None,
                    ),
                    _ => result(assertion, "unresolved", None, Some("Repeated setup checkpoints are unavailable")),
                },
                Assertion::ExclusiveFlags { scope, flags, .. } => match flags_of(after, scope) {
                    None => result(assertion, "unresolved", None, Some("Flag scope is undeclared")),
                    Some(declared) => {
                        let active: Vec<&String> = flags.iter().filter(|flag| declared.contains(flag)).collect();
                        result(assertion, if active.len() <= 1 { "passed" } else { "failed" }, Some(json!(active)), None)
                    }
                },
                Assertion::Cleanup { scope, flags, targets, .. } => {
                    let declared = flags_of(after, scope);
                    let event_targets = if scope == "ROOT" {
                        after.scenario.event_targets.as_ref()
                    } else {
                        after.scenario.scopes.as_ref().and_then(|scopes| scopes.get(scope)).and_then(|binding| binding.event_targets.as_ref())
                    };
                    if declared.is_none() && !flags.is_empty() {
                        return result(assertion, "unresolved", None, Some("Cleanup flag scope is undeclared"));
                    }
                    let lingering_flags: Vec<&String> = flags.iter().filter(|flag| declared.is_some_and(|declared| declared.contains(flag))).collect();
                    let lingering_targets: Vec<&String> = targets.iter().filter(|target| event_targets.is_some_and(|map| map.contains_key(*target))).collect();
                    result(
                        assertion,
                        if lingering_flags.is_empty() && lingering_targets.is_empty() { "passed" } else { "failed" },
                        Some(json!({ "lingeringFlags": lingering_flags, "lingeringTargets": lingering_targets })),
                        None,
                    )
                }
            }
        })
        .collect()
}

#[derive(Clone, Debug, Deserialize)]
pub struct Selector {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub option: Option<String>,
}

impl Selector {
    fn details(&self) -> Value {
        let mut value = serde_json::Map::new();
        value.insert("kind".into(), json!(self.kind));
        value.insert("id".into(), json!(self.id));
        if let Some(option) = &self.option {
            value.insert("option".into(), json!(option));
        }
        Value::Object(value)
    }
}

const EVENT_KINDS: &[&str] = &["country_event", "state_event", "news_event", "unit_leader_event", "operative_leader_event"];
const OPTION_METADATA: &[&str] = &["name", "ai_chance", "trigger", "highlighted", "original_tag_only", "show_but_dont_execute"];

fn active_document_index(snapshot: &Snapshot, path: &str) -> Option<usize> {
    snapshot.files.iter().position(|file| file.display_path == path && file.shadowed_by.is_none())
}

fn missing_block(id: &str, path: &str) -> ServiceError {
    ServiceError::new("MECHANIC_SOURCE_MISSING", "Selected source has no effect block").with("id", id).with("path", path)
}

/// `selectMechanicSource`.
fn select_source<'a>(
    snapshot: &Snapshot,
    corpus: &'a Corpus<'_>,
    decisions: &'a [hoi4_decision::DecisionSource<'a>],
    selector: &Selector,
) -> Outcome<Source<'a>> {
    if selector.kind == "decision" {
        let decision = decisions.iter().find(|decision| decision.id == selector.id);
        let path = decision.map(|decision| decision.path.clone()).unwrap_or_default();
        let block = decision.and_then(|decision| match decision.fields.get(Field::CompleteEffect).first() {
            Some(Assignment { value: Node::Block(block), .. }) => Some(block),
            _ => None,
        });
        return match block {
            Some(block) => Ok(Source { id: selector.id.clone(), path, block: Held::Borrowed(block) }),
            None => Err(missing_block(&selector.id, &path)),
        };
    }
    let kind = match selector.kind.as_str() {
        "focus_reward" => SymbolKind::Focus,
        "event_option" => SymbolKind::Event,
        _ => SymbolKind::ScriptedEffect,
    };
    let symbol = snapshot.index.find(kind, &selector.id);
    let path = symbol.map(|symbol| snapshot.path(symbol.file).to_string());
    let document = path.as_deref().and_then(|path| active_document_index(snapshot, path)).and_then(|index| corpus.document(index));
    let (Some(path), Some(document)) = (path, document) else {
        return Err(ServiceError::new("MECHANIC_SOURCE_MISSING", "Selected source definition is absent").with_details(selector.details()));
    };
    let root = &document.document.root;
    if selector.kind == "scripted_effect" {
        let block = root.assignments().find(|assignment| assignment.key.value == selector.id).and_then(|assignment| match &assignment.value {
            Node::Block(block) => Some(block),
            Node::Scalar(_) => None,
        });
        return match block {
            Some(block) => Ok(Source { id: selector.id.clone(), path, block: Held::Borrowed(block) }),
            None => Err(missing_block(&selector.id, &path)),
        };
    }
    if selector.kind == "event_option" {
        let Some(option_name) = &selector.option else {
            return Err(ServiceError::new("MECHANIC_OPTION_REQUIRED", "Event option selector requires option"));
        };
        let event = root.assignments().find(|candidate| {
            EVENT_KINDS.contains(&&*candidate.key.value)
                && matches!(&candidate.value, Node::Block(block) if block.first_scalar("id").is_some_and(|id| id.value == selector.id))
        });
        let option = event.and_then(|event| match &event.value {
            Node::Block(block) => block.assignments().filter(|candidate| candidate.key.value == "option").find(
                |candidate| matches!(&candidate.value, Node::Block(option) if option.first_scalar("name").is_some_and(|name| &name.value == option_name)),
            ),
            Node::Scalar(_) => None,
        });
        let Some(Assignment { value: Node::Block(option), .. }) = option else {
            return Err(ServiceError::new("MECHANIC_OPTION_MISSING", "Selected event option is absent").with_details(selector.details()));
        };
        let copy = copy_block(option, &|text: &str| text.to_string(), OPTION_METADATA);
        return Ok(Source { id: format!("{}:{}", selector.id, option_name), path, block: Held::Owned(copy) });
    }
    let focus = root
        .assignments()
        .filter(|assignment| assignment.key.value == "focus_tree")
        .flat_map(|tree| match &tree.value {
            Node::Block(block) => block.assignments().filter(|assignment| assignment.key.value == "focus").collect::<Vec<_>>(),
            Node::Scalar(_) => Vec::new(),
        })
        .find(|candidate| matches!(&candidate.value, Node::Block(block) if block.first_scalar("id").is_some_and(|id| id.value == selector.id)));
    let reward = focus.and_then(|focus| match &focus.value {
        Node::Block(block) => {
            block.assignments().find(|assignment| assignment.key.value == "completion_reward").and_then(|assignment| match &assignment.value {
                Node::Block(reward) => Some(reward),
                Node::Scalar(_) => None,
            })
        }
        Node::Scalar(_) => None,
    });
    match reward {
        Some(block) => Ok(Source { id: selector.id.clone(), path, block: Held::Borrowed(block) }),
        None => Err(missing_block(&selector.id, &path)),
    }
}

/// `scriptedEffectSources`.
fn scripted_effect_sources<'a>(snapshot: &Snapshot, corpus: &'a Corpus<'_>) -> HashMap<String, Source<'a>> {
    let mut by_path: BTreeMap<u32, Vec<&crate::snapshot::Sym>> = BTreeMap::new();
    for symbol in &snapshot.index.symbols {
        if symbol.kind != SymbolKind::ScriptedEffect || symbol.overridden || symbol.source_shadowed {
            continue;
        }
        by_path.entry(symbol.file).or_default().push(symbol);
    }
    let mut result = HashMap::new();
    for (file, symbols) in by_path {
        let path = snapshot.path(file);
        let Some(document) = active_document_index(snapshot, path).and_then(|index| corpus.document(index)) else { continue };
        let mut blocks: HashMap<&str, &hoi4_engine::symbol_index::reader::Block<'_>> = HashMap::new();
        for definition in document.document.root.assignments() {
            if let Node::Block(block) = &definition.value {
                blocks.entry(&definition.key.value).or_insert(block);
            }
        }
        for symbol in symbols {
            if let Some(block) = blocks.get(symbol.id.as_str()) {
                result.insert(symbol.id.clone(), Source { id: symbol.id.clone(), path: path.to_string(), block: Held::Borrowed(block) });
            }
        }
    }
    result
}

/// A scanned file whose bytes the corpus reads again from disk, so a second copy of the sources
/// is not held in memory.
pub fn lazy_file(file: &ScannedFile) -> ScannedFile {
    ScannedFile {
        absolute_path: file.absolute_path.clone(),
        display_path: file.display_path.clone(),
        relative_path: file.relative_path.clone(),
        root_kind: file.root_kind,
        load_order: file.load_order,
        size: file.size,
        modified_ms: file.modified_ms,
        sha256: file.sha256.clone(),
        bytes: Vec::new(),
        shadowed_by: file.shadowed_by.clone(),
    }
}

/// A JavaScript `RangeError`: the tool boundary reports it as an internal error, the scenario suite
/// reads its message.
fn range_error(message: &str) -> ServiceError {
    ServiceError::new("RangeError", message)
}

/// `runMechanicCase`: the report fields of the case.
pub fn run_mechanic_case(snapshot: &Snapshot, test: &Value) -> Outcome<serde_json::Map<String, Value>> {
    let store = TextStore::new(snapshot.files.iter().map(lazy_file).collect());
    let corpus = Corpus::new(&store);
    let facts = SnapshotFacts { revision: &snapshot.revision, complete: snapshot.complete, skipped_source_count: snapshot.skipped_source_count as u64 };
    let decision_snapshot = hoi4_decision::Snapshot::build(&facts, &corpus).map_err(|refusal| ServiceError::new(&refusal.code, refusal.message))?;
    let helpers = scripted_effect_sources(snapshot, &corpus);
    let scenario = test.get("scenario").ok_or_else(|| ServiceError::new("invalid_request", "mechanic test has no scenario"))?;
    let mut interpreter =
        Interpreter::new(scenario, &decision_snapshot.definitions, &helpers).map_err(|message| ServiceError::new("invalid_request", message))?;
    let before = interpreter.state().clone();
    let mut checkpoints: Vec<State> = vec![before.clone()];
    let decisions = &decision_snapshot.inventory.decisions;
    let steps = test.get("steps").and_then(Value::as_array).ok_or_else(|| ServiceError::new("invalid_request", "mechanic test has no steps"))?;
    for step in steps {
        if step.get("kind").and_then(Value::as_str) == Some("advance_days") {
            let days = step.get("days").and_then(Value::as_i64).ok_or_else(|| range_error("Explicit time advance must be between zero and 36500 days"))?;
            interpreter.advance_days(days).map_err(|message| range_error(&message))?;
        } else {
            let selector: Selector = serde_json::from_value(step.get("source").cloned().unwrap_or(Value::Null))
                .map_err(|error| ServiceError::new("invalid_request", error.to_string()))?;
            let source = select_source(snapshot, &corpus, decisions, &selector)?;
            let repeat = step.get("repeat").and_then(Value::as_u64).unwrap_or(1);
            for _ in 0..repeat {
                if selector.kind == "decision" {
                    let Some(decision) = decisions.iter().find(|decision| decision.id == selector.id) else {
                        return Err(ServiceError::new("MECHANIC_SOURCE_MISSING", "Selected decision is absent").with_details(selector.details()));
                    };
                    let cost = inspect_decision_cost(&decision_snapshot, decision, &interpreter.state().scenario);
                    if cost.kind == CostKind::Invalid || cost.affordable == TriState::Unresolved || !cost.unresolved.is_empty() {
                        interpreter.unresolved_decision(&decision.path, "Decision cost or eligibility is unresolved");
                        continue;
                    }
                    if cost.affordable == TriState::False {
                        interpreter.skip_decision(&decision.path, "Decision is unaffordable");
                        continue;
                    }
                    if cost.kind == CostKind::EnginePoliticalPower {
                        match cost.amount {
                            None => {
                                interpreter.unresolved_decision(&decision.path, "Engine cost amount is unresolved");
                                continue;
                            }
                            Some(amount) => interpreter.pay_decision_cost(amount, &decision.path),
                        }
                    }
                }
                interpreter.execute(&source, "ROOT");
            }
        }
        checkpoints.push(interpreter.state().clone());
    }
    let assertions: Vec<Assertion> = serde_json::from_value(test.get("assertions").cloned().unwrap_or(Value::Null))
        .map_err(|error| ServiceError::new("invalid_request", error.to_string()))?;
    let execution = interpreter.result();
    let results = evaluate_assertions(&assertions, &before, execution.state, &checkpoints, execution.trace);
    let status = if results.iter().any(|item| item.status == "failed") {
        "failed"
    } else if results.iter().any(|item| item.status == "unresolved") || !execution.complete {
        "unresolved"
    } else {
        "passed"
    };
    let mut unknown: Vec<&String> = execution.state.unknown.iter().collect();
    unknown.sort_by(|left, right| compare_code_units(left, right));
    let mut report = serde_json::Map::new();
    report.insert("id".into(), test.get("id").cloned().unwrap_or(Value::Null));
    report.insert("sourceRevision".into(), json!(snapshot.revision));
    report.insert("status".into(), json!(status));
    report.insert("assertions".into(), Value::Array(results.iter().map(AssertionResult::to_value).collect()));
    report.insert("trace".into(), Value::Array(execution.trace.iter().map(|trace| trace.to_value()).collect()));
    report.insert("unresolved".into(), json!(execution.unresolved));
    report.insert("finalState".into(), execution.state.scenario_json());
    report.insert("unknown".into(), json!(unknown));
    report.insert("day".into(), json!(execution.state.day));
    Ok(report)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Arguments {
    test: Value,
    #[serde(default)]
    expected_revision: Option<String>,
}

fn run(request: &Value) -> Outcome<ServiceResult> {
    let call = read_call::<Arguments>(request)?;
    let (arguments, workspace) = (call.arguments, call.workspace);
    validate_mechanic_case(&arguments.test).map_err(|message| ServiceError::new("invalid_request", message))?;
    let snapshot = Snapshot::scan(&workspace, &|_, _| false)?;
    if let Some(expected) = &arguments.expected_revision
        && expected != &snapshot.revision
    {
        return Err(ServiceError::new("MECHANIC_SOURCE_STALE", "Mechanic source revision changed")
            .with("expectedRevision", expected.as_str())
            .with("observedRevision", snapshot.revision.as_str()));
    }
    let mut report = serde_json::Map::new();
    report.insert("schemaVersion".into(), json!("mechanic-test.v1"));
    report.extend(
        run_mechanic_case(&snapshot, &arguments.test)
            .map_err(|error| if error.code == "RangeError" { crate::wire::internal_error("RangeError", &error.message) } else { error })?,
    );
    let report = Value::Object(report);
    let report_hash = hash_canonical(&report);
    let evidence = analysis_source_evidence(&snapshot, None, &BTreeMap::new());
    let link = publish_report(
        &workspace,
        &tool_version(&workspace),
        &Report {
            name: format!("mechanic-{}.json", &report_hash[..24]),
            content: format!("{}\n", canonical_json(&report)),
            kind: "mechanic-test",
            schema_version: "mechanic-test.v1",
            description: "Revision-pinned mechanic trace and assertion evidence",
            evidence: &evidence,
            before_revision: &snapshot.revision,
            after_revision: None,
            metadata: None,
        },
    )?;
    let assertions = report["assertions"].as_array().cloned().unwrap_or_default();
    let count = |status: &str| assertions.iter().filter(|item| item["status"] == status).count();
    let unresolved_trace = report["unresolved"].as_array().map(Vec::len).unwrap_or(0);
    let status = report["status"].as_str().unwrap_or("unresolved").to_string();
    let steps = arguments.test.get("steps").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    let mut result = ServiceResult::empty(
        &workspace.id,
        json!({
            "sourceRevision": snapshot.revision,
            "reportHash": report_hash,
            "status": status,
            "assertions": assertions.len(),
            "passed": count("passed"),
            "failed": count("failed"),
            "unresolved": count("unresolved") + unresolved_trace,
            "steps": steps,
        }),
    );
    result.code = match status.as_str() {
        "passed" => "MECHANIC_TEST_PASSED",
        "failed" => "MECHANIC_TEST_FAILED",
        _ => "MECHANIC_TEST_UNRESOLVED",
    }
    .to_string();
    result.artifacts = vec![link];
    let displays: Vec<String> = snapshot.files.iter().map(|file| file.display_path.clone()).collect();
    result.set_inline_files_scanned(&displays);
    let passed = status == "passed";
    result.validation = json!({
        "passed": passed,
        "checks": [{
            "id": "mechanic-assertions",
            "passed": passed,
            "message": if passed { "All declared mechanic assertions passed" } else { "Inspect the linked trace for failed or unresolved assertions" },
        }],
    });
    Ok(result)
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.mechanic_test", |_: &OpContext, request, _| -> OpResponse { answer(run(request)) });
}

#[allow(dead_code)]
fn unused(value: Option<&ScenarioValue>) -> Option<f64> {
    numeric(value)
}
