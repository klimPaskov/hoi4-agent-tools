//! Engine operations of the probability analyzer.
//!
//! New in the port; the TypeScript `ProbabilityAnalyzer` keeps workspace scanning, result
//! assembly, caching, rendering and artifacts, and calls these operations for the analysis. Every
//! operation is stateless: the request carries the scan's file metadata (the engine reads the
//! files from their absolute paths and refuses one whose SHA-256 differs), the source selector and
//! the scenarios, and the engine parses, discovers the weighted surface and answers.
//!
//! * `probability.inventory`: `{ files, revision, source, candidatePool }` → the adapter inventory.
//! * `probability.surface`: `{ files, revision, source, candidatePool, adapter? }` → `{ adapter, surface }`
//!   with the inspection form of the surface (candidates, required inputs, analysis support).
//! * `probability.evaluate`: the same plus `{ scenarios, horizonDays? }` → `{ adapter, surface, scenarios }`.
//!
//! A refusal keeps the TypeScript service error code and its details.

use hoi4_core::files::ScannedFile;
use hoi4_core::ops::{OpResponse, Registry};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::adapters::probability_adapter;
use crate::compare::{AcceptanceBand, ComparisonSide, compare_probability_results};
use crate::corpus::{Corpus, Provider, TextStore};
use crate::custom_pool::{custom_pool_scenarios, custom_surface};
use crate::definitions::Definitions;
use crate::shared::{Shared, with_shared};
use crate::evaluation::{evaluate_exact_candidates, evaluate_surface_scenarios};
use crate::model::{AdapterId, CustomWeightedPoolManifest, Provenance, SamplingMethod, Scenario, ScenarioAnalysis, ScenarioSet, WeightedSurface};
use crate::sequence::{SequenceError, analyze_sequence};
use crate::simulation::simulate_surface;
use crate::source_analysis::{
    InlineSource, ServiceError, SourceInput, blocking_inspection_unresolved, discover_weighted_surface, inventory_weighted_surfaces, missing_scenario_inputs,
    resolve_source_backed_adapter,
};
use crate::sweep::{SweepError, SweepRequest, sweep_surface};

fn strip_framing(request: &Value) -> Value {
    let mut fields = request.clone();
    if let Some(map) = fields.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            map.remove(framing);
        }
    }
    fields
}

fn parse<T: for<'de> Deserialize<'de>>(op: &str, request: &Value) -> Result<T, OpResponse> {
    serde_json::from_value(strip_framing(request)).map_err(|error| OpResponse::error("invalid_request", format!("invalid {op} request: {error}")))
}

/// A refusal: the code, the message and the details spread into the error object, which is the
/// shape the engine client turns back into a service error.
fn refusal(code: &str, message: &str, details: Option<&serde_json::Map<String, Value>>) -> OpResponse {
    let mut body = serde_json::Map::new();
    body.insert("code".to_string(), Value::from(code));
    body.insert("message".to_string(), Value::from(message));
    for (key, value) in details.into_iter().flatten() {
        if key != "code" && key != "message" {
            body.insert(key.clone(), value.clone());
        }
    }
    OpResponse { result: Err(Value::Object(body)), payload: Vec::new() }
}

fn service_error(error: ServiceError) -> OpResponse {
    let details: Option<serde_json::Map<String, Value>> =
        error.details.as_ref().map(|map| map.iter().map(|(key, value)| (key.clone(), value.clone())).collect());
    refusal(&error.code, &error.message, details.as_ref())
}

/// A success: the answer is the payload (a header line is bounded), and the header says its format.
fn answer(value: Value) -> OpResponse {
    match serde_json::to_vec(&value) {
        Ok(bytes) => OpResponse::ok_with_payload(json!({ "format": "json" }), bytes),
        Err(error) => OpResponse::error("internal", error.to_string()),
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> OpResponse {
    match serde_json::to_value(value) {
        Ok(value) => answer(value),
        Err(error) => OpResponse::error("internal", error.to_string()),
    }
}

/// The part of every request that selects the weighted source.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceSelection {
    files: Vec<ScannedFile>,
    revision: String,
    #[serde(default)]
    source: Option<SourceInput>,
    #[serde(default)]
    candidate_pool: Vec<String>,
    #[serde(default)]
    adapter: Option<AdapterId>,
    /// A custom weighted-pool manifest replaces the source: its surface is built from it.
    #[serde(default)]
    custom_pool_manifest: Option<CustomWeightedPoolManifest>,
    /// `hashCanonical(manifest)` as the TypeScript computed it from the request.
    #[serde(default)]
    source_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvaluateRequest {
    #[serde(flatten)]
    selection: SourceSelection,
    scenarios: Vec<Scenario>,
    #[serde(default)]
    horizon_days: Option<f64>,
}

/// `{ id: 'inspection', state: {} }`: the scenario of the inspection report.
fn inspection_scenario() -> Scenario {
    serde_json::from_value(json!({ "id": "inspection", "state": {} })).expect("a minimal scenario")
}

fn referenced_provenance(evaluated: &[Provenance], own: &[Provenance]) -> Vec<Provenance> {
    evaluated.iter().filter(|item| !own.iter().any(|source| source.path == item.path && source.symbol == item.symbol)).cloned().collect()
}

/// The surface in the form of the TypeScript inspection report (without the game version check).
pub fn inspection_surface(surface: &WeightedSurface<'_>, definitions: &Definitions<'_>) -> Value {
    let inspected = evaluate_exact_candidates(surface, &inspection_scenario(), definitions);
    let blocking: Vec<Vec<_>> = inspected
        .iter()
        .map(|item| blocking_inspection_unresolved(item.eligibility, &item.eligibility_unresolved, &item.value_unresolved, &item.external_unresolved))
        .collect();
    let all_blocking: Vec<_> = blocking.iter().flatten().cloned().collect();
    let candidates: Vec<Value> = surface
        .candidates
        .iter()
        .zip(&inspected)
        .zip(&blocking)
        .map(|((candidate, evaluated), blocked)| {
            let required = missing_scenario_inputs(blocked);
            let support = if !required.is_empty() {
                "requires_scenario"
            } else if !blocked.is_empty() {
                "unresolved_source"
            } else if surface.adapter.selection_rule == crate::model::SelectionRule::ScoreOnly {
                "score_only"
            } else if surface.adapter.complete_pool_required && !surface.pool_complete {
                "requires_complete_pool"
            } else {
                "exact"
            };
            json!({
                "id": candidate.id,
                "sourceKind": candidate.source_kind,
                "provenance": candidate.provenance,
                "hasEligibility": candidate.eligibility_block.is_some(),
                "hasWeightBlock": candidate.weight_block.is_some() || candidate.value_expression.is_some(),
                "requiredInputs": required,
                "referencedProvenance": referenced_provenance(&evaluated.provenance, &candidate.provenance),
                "analysisSupport": support,
            })
        })
        .collect();
    json!({
        "id": surface.id,
        "adapter": surface.adapter,
        "poolComplete": surface.pool_complete,
        "sourceRevision": surface.source_revision,
        "sourceHash": surface.source_hash,
        "filesScanned": surface.files_scanned,
        "candidateCount": surface.candidates.len(),
        "candidates": candidates,
        "requiredInputs": missing_scenario_inputs(&all_blocking),
        "unsupported": surface.unsupported,
    })
}

/// The corpus, inline source and definitions of a request, lent to `then`.
fn with_sources<T>(
    selection: &SourceSelection,
    shared: &Shared<'_>,
    then: impl for<'a, 't> FnOnce(&'a Corpus<'t>, Option<&'a crate::model::SourceDocument<'a>>, &SourceInput) -> T,
) -> T {
    let store = TextStore::new(selection.files.clone());
    let provider: &dyn Provider<'_> = shared;
    let corpus = Corpus::with_provider(&store, Some(provider));
    let source = selection.source.clone().unwrap_or_default();
    let inline_source = InlineSource::from_input(&source);
    let inline_document = inline_source.as_ref().map(|inline| inline.document());
    then(&corpus, inline_document.as_ref(), &source)
}

fn inventory(request: &Value, shared: &Shared<'_>) -> OpResponse {
    let selection: SourceSelection = match parse("probability.inventory", request) {
        Ok(selection) => selection,
        Err(error) => return error,
    };
    with_sources(&selection, shared, |corpus, inline, source| {
        match inventory_weighted_surfaces(corpus, &selection.revision, source, inline, &selection.candidate_pool, None) {
            Ok(inventory) => to_json(&inventory),
            Err(error) => service_error(error),
        }
    })
}

fn resolve<'a, 't: 'a>(
    selection: &SourceSelection,
    corpus: &'a Corpus<'t>,
    inline: Option<&'a crate::model::SourceDocument<'a>>,
    source: &SourceInput,
) -> Result<(AdapterId, WeightedSurface<'a>), ServiceError> {
    if let Some(manifest) = &selection.custom_pool_manifest {
        let hash = selection.source_hash.clone().unwrap_or_default();
        return Ok((AdapterId::CustomWeightedPool, custom_surface(manifest, &selection.revision, &hash)));
    }
    // A requested adapter is discovered once and its surface kept. Only an empty surface or an
    // unmatched identifier goes on to `resolve_source_backed_adapter`, which builds the refusal
    // that names the adapters that do have weighted blocks here.
    if let Some(requested) = selection.adapter.filter(|requested| *requested != AdapterId::CustomWeightedPool) {
        match phase("discover", || discover_weighted_surface(corpus, &selection.revision, requested, source, inline, &selection.candidate_pool)) {
            Ok(surface) => return Ok((requested, surface)),
            Err(error) if error.code == "PROBABILITY_SURFACE_EMPTY" || error.code == "PROBABILITY_IDENTIFIER_NOT_FOUND" => {}
            Err(error) => return Err(error),
        }
    }
    let adapter = phase("resolve_adapter", || resolve_source_backed_adapter(corpus, &selection.revision, source, inline, &selection.candidate_pool, selection.adapter))?;
    let surface = phase("discover", || discover_weighted_surface(corpus, &selection.revision, adapter, source, inline, &selection.candidate_pool))?;
    Ok((adapter, surface))
}

fn surface(request: &Value, shared: &Shared<'_>) -> OpResponse {
    let selection: SourceSelection = match parse("probability.surface", request) {
        Ok(selection) => selection,
        Err(error) => return error,
    };
    with_sources(&selection, shared, |corpus, inline, source| match resolve(&selection, corpus, inline, source) {
        Ok((adapter, surface)) => {
            let definitions = phase("defs", || Definitions::build(corpus));
            answer(json!({ "adapter": adapter, "surface": inspection_surface(&surface, &definitions) }))
        }
        Err(error) => service_error(error),
    })
}

fn evaluate(request: &Value, shared: &Shared<'_>) -> OpResponse {
    let request: EvaluateRequest = match parse("probability.evaluate", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    with_sources(&request.selection, shared, |corpus, inline, source| match resolve(&request.selection, corpus, inline, source) {
        Ok((adapter, surface)) => {
            let definitions = phase("defs", || Definitions::build(corpus));
            let scenarios = phase("evaluate", || evaluate_surface_scenarios(&surface, &request.scenarios, &definitions, request.horizon_days));
            match serde_json::to_value(&scenarios) {
                Ok(scenarios) => { let inspected = phase("inspect", || inspection_surface(&surface, &definitions)); phase("answer", || answer(json!({ "adapter": adapter, "surface": inspected, "scenarios": scenarios }))) }
                Err(error) => OpResponse::error("internal", error.to_string()),
            }
        }
        Err(error) => service_error(error),
    })
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("probability.sweep", |_, request, _| {
        let request = request.clone();
        with_shared(move |shared| traced("sweep", || sweep(&request, shared)))
    });
    registry.add_fn("probability.simulate", |_, request, _| {
        let request = request.clone();
        with_shared(move |shared| traced("simulate", || simulate(&request, shared)))
    });
    registry.add_fn("probability.sequence", |_, request, _| sequence(request));
    registry.add_fn("probability.custom_pool", |_, request, _| custom_pool(request));
    registry.add_fn("probability.compare", |_, request, _| compare(request));
    registry.add_fn("probability.inventory", |_, request, _| {
        let request = request.clone();
        with_shared(move |shared| traced("inventory", || inventory(&request, shared)))
    });
    registry.add_fn("probability.surface", |_, request, _| {
        let request = request.clone();
        with_shared(move |shared| traced("surface", || surface(&request, shared)))
    });
    registry.add_fn("probability.evaluate", |_, request, _| {
        let request = request.clone();
        with_shared(move |shared| traced("evaluate", || evaluate(&request, shared)))
    });
    // Fixed so the catalogue cannot drift from the TypeScript one unnoticed: `probability.adapters`
    // answers the Rust catalogue for the parity check.
    registry.add_fn("probability.adapters", |_, _, _| {
        let adapters: Vec<_> = crate::adapters::probability_adapters().iter().collect();
        let custom = probability_adapter(AdapterId::CustomWeightedPool);
        to_json(&json!({ "adapters": adapters, "custom": custom }))
    });
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SweepWire {
    #[serde(flatten)]
    selection: SourceSelection,
    scenarios: Vec<Scenario>,
    paths: Vec<String>,
    steps: u64,
    #[serde(default)]
    pairwise: bool,
    #[serde(default)]
    find_rank_reversals: bool,
}

fn sweep(request: &Value, shared: &Shared<'_>) -> OpResponse {
    let request: SweepWire = match parse("probability.sweep", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    with_sources(&request.selection, shared, |corpus, inline, source| match resolve(&request.selection, corpus, inline, source) {
        Ok((_, surface)) => {
            let definitions = phase("defs", || Definitions::build(corpus));
            let sweep_request = SweepRequest {
                paths: request.paths.clone(),
                steps: request.steps,
                pairwise: request.pairwise,
                find_rank_reversals: request.find_rank_reversals,
            };
            match sweep_surface(&surface, &request.scenarios, &definitions, &sweep_request, &|| false) {
                Ok(result) => match (serde_json::to_value(&result.body), serde_json::to_value(&result.defaulted_ranges)) {
                    (Ok(body), Ok(ranges)) => answer(json!({ "sweep": body, "defaultedRanges": ranges })),
                    _ => OpResponse::error("internal", "the sweep result is not serialisable"),
                },
                Err(SweepError::Service(error)) => service_error(error),
                Err(SweepError::Cancelled(_)) => OpResponse::error("ABORT_ERROR", "This operation was aborted"),
            }
        }
        Err(error) => service_error(error),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulateWire {
    #[serde(flatten)]
    selection: SourceSelection,
    scenarios: Vec<Scenario>,
    samples: u64,
    seed: f64,
    confidence_level: f64,
    sampling_method: SamplingMethod,
    rare_outcome_minimum_observations: f64,
}

fn simulate(request: &Value, shared: &Shared<'_>) -> OpResponse {
    let request: SimulateWire = match parse("probability.simulate", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    with_sources(&request.selection, shared, |corpus, inline, source| match resolve(&request.selection, corpus, inline, source) {
        Ok((_, surface)) => {
            let definitions = phase("defs", || Definitions::build(corpus));
            match simulate_surface(
                &surface,
                &request.scenarios,
                &definitions,
                request.samples,
                request.seed,
                request.confidence_level,
                request.sampling_method,
                request.rare_outcome_minimum_observations,
                &|| false,
            ) {
                Ok(result) => match (serde_json::to_value(&result.summaries), serde_json::to_value(&result.unresolved)) {
                    (Ok(summaries), Ok(unresolved)) => answer(json!({ "summaries": summaries, "unresolved": unresolved })),
                    _ => OpResponse::error("internal", "the simulation result is not serialisable"),
                },
                Err(_) => OpResponse::error("ABORT_ERROR", "This operation was aborted"),
            }
        }
        Err(error) => service_error(error),
    })
}

fn sequence_error(error: SequenceError) -> OpResponse {
    refusal(error.code, &error.message, error.details.as_object())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SequenceWire {
    manifest: CustomWeightedPoolManifest,
    scenario: Scenario,
    horizon_days: f64,
    max_steps: f64,
    samples: f64,
    seed: f64,
    confidence_level: f64,
}

fn sequence(request: &Value) -> OpResponse {
    let request: SequenceWire = match parse("probability.sequence", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    match analyze_sequence(
        &request.manifest,
        &request.scenario,
        request.horizon_days,
        request.max_steps,
        request.samples,
        request.seed,
        request.confidence_level,
        &|| false,
    ) {
        Ok(analysis) => match (serde_json::to_value(&analysis.summary), serde_json::to_value(&analysis.unresolved)) {
            (Ok(summary), Ok(unresolved)) => answer(json!({ "summary": summary, "unresolved": unresolved })),
            _ => OpResponse::error("internal", "the sequence result is not serialisable"),
        },
        Err(error) => sequence_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomWire {
    manifest: CustomWeightedPoolManifest,
    scenario_set: ScenarioSet,
    source_revision: String,
    source_hash: String,
}

/// `customPoolScenarios` over the surface of a manifest.
fn custom_pool(request: &Value) -> OpResponse {
    let request: CustomWire = match parse("probability.custom_pool", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    let surface = custom_surface(&request.manifest, &request.source_revision, &request.source_hash);
    match custom_pool_scenarios(&surface, &request.manifest, &request.scenario_set) {
        Ok(scenarios) => to_json(&json!({ "scenarios": scenarios })),
        Err(error) => sequence_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SideWire {
    analysis_id: String,
    scenario_hash: String,
    adapter_id: String,
    adapter_version: String,
    scenarios: Vec<ScenarioAnalysis>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompareWire {
    before: SideWire,
    after: SideWire,
    #[serde(default)]
    acceptance_bands: Vec<AcceptanceBand>,
}

fn side(wire: &SideWire) -> ComparisonSide<'_> {
    ComparisonSide {
        analysis_id: &wire.analysis_id,
        scenario_hash: &wire.scenario_hash,
        adapter_id: &wire.adapter_id,
        adapter_version: &wire.adapter_version,
        scenarios: &wire.scenarios,
    }
}

fn compare(request: &Value) -> OpResponse {
    let request: CompareWire = match parse("probability.compare", request) {
        Ok(request) => request,
        Err(error) => return error,
    };
    to_json(&compare_probability_results(&side(&request.before), &side(&request.after), &request.acceptance_bands))
}

// TEMP trace (removed before the commit).
thread_local! {
    static PHASES: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn phase<T>(label: &str, run: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let value = run();
    PHASES.with(|phases| phases.borrow_mut().push((label.to_string(), started.elapsed().as_millis() as u64)));
    value
}

fn traced(op: &str, run: impl FnOnce() -> OpResponse) -> OpResponse {
    use std::sync::atomic::Ordering::Relaxed;
    let Ok(path) = std::env::var("HOI4_P7_TRACE") else { return run() };
    crate::corpus::TRACE_LOAD_NS.store(0, Relaxed);
    crate::corpus::TRACE_PARSE_NS.store(0, Relaxed);
    crate::corpus::TRACE_FILES_LOADED.store(0, Relaxed);
    crate::corpus::TRACE_BYTES_LOADED.store(0, Relaxed);
    PHASES.with(|phases| phases.borrow_mut().clear());
    let started = std::time::Instant::now();
    let response = run();
    let phases = PHASES.with(|phases| phases.borrow().iter().map(|(label, ms)| format!("{label}={ms}")).collect::<Vec<_>>().join(" "));
    let line = format!(
        "{op} total_ms={} load_ms={} parse_ms={} files={} bytes={} reply_bytes={} {phases}\n",
        started.elapsed().as_millis(),
        crate::corpus::TRACE_LOAD_NS.load(Relaxed) / 1_000_000,
        crate::corpus::TRACE_PARSE_NS.load(Relaxed) / 1_000_000,
        crate::corpus::TRACE_FILES_LOADED.load(Relaxed),
        crate::corpus::TRACE_BYTES_LOADED.load(Relaxed),
        response.payload.len(),
    );
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
    response
}
