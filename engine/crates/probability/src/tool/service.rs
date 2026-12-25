//! The `ProbabilityAnalyzer` flows. Owner: agent C. API contract: every request is the camelCase JSON
//! of the TypeScript request interface with every schema default already applied (operations.rs
//! applies them), every answer is the JSON of the TypeScript result interface.
//!
//! ```text
//! pub struct Analyzer<'a> { ctx: &'a ToolCtx }
//! impl<'a> Analyzer<'a> {
//!     pub fn new(ctx: &'a ToolCtx) -> Self
//!     pub fn inspect(&self, request: &Value) -> ToolResult<Value>    // ProbabilityInspectResult
//!     pub fn evaluate(&self, request: &Value) -> ToolResult<Value>   // ProbabilityAnalysisResult
//!     pub fn sweep / simulate / sequence / compare / render (&self, request: &Value) -> ToolResult<Value>
//! }
//! pub fn clear_caches()
//! ```
//!
//! Ported from `ProbabilityAnalyzer` and the module state of `src/hoi4_agent_tools/probability/service.ts`
//! (`analyzerState`, `rememberAnalysis`, `clearCaches`, `retainedAnalysis`, `scan`, `verifyGameVersion`,
//! `metadata`, `buildResult`, `store`, `inspect`, `analyzeUnstored`, `evaluate`, `sweep`, `simulate`,
//! `sequence`, `compare` and `render`). The analysis itself is answered in process by the `probability.*`
//! engine operations of `ops.rs`, called with the request bodies `engine-analysis.ts` built.
//!
//! The workspace and the principal come from the [`ToolCtx`], so a request's own `workspaceId`,
//! `principal`, `signal` and `refresh` are not read (a call scans the workspace afresh, there is no scan
//! cache). Optional fields follow the JSON rule of the port: a TypeScript `undefined` is a missing key
//! (or a `null`, which no schema allows for an optional field).

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use hoi4_core::canonical::{canonical_json, compare_code_units, hash_canonical};
use serde_json::{Map, Value, json};

use super::diagnostics::{
    DiagnosticOptions, VERIFIED_GAME_CHECKSUM, VERIFIED_GAME_RAW_VERSION, VERIFIED_GAME_VERSION, custom_surface, deduplicate_unresolved, diagnostics_for,
    filter_candidate_metrics, game_version_diagnostics, resolved_thresholds, result_status, result_without_resources, surface_report, visual_outputs,
};
use super::render::render_probability_result;
use super::scan::{Snapshot, probability_domain_scan_patterns, probability_shared_definition_patterns, scan_workspace};
use super::store;
use super::{ToolCtx, ToolError, ToolResult, call_op};
use crate::adapters::probability_adapters;
use crate::sequence::js_number_text;
use crate::simulation::locale_compare;

/// `PACKAGE_VERSION` of `src/hoi4_agent_tools/version.ts`. The workspace Cargo version (0.1.0) is not the
/// package version, so this is the literal of version.ts and follows it.
pub const PACKAGE_VERSION: &str = "4.22.3";

/// `ANALYSIS_CACHE_ENTRIES`.
const ANALYSIS_CACHE_ENTRIES: usize = 16;

// ---------------------------------------------------------------------------------------------
// The analysis cache (`analyzerState`, `rememberAnalysis`). One cache for the process: the
// TypeScript kept one per engine, and a result names its workspace in its metadata and its cache key.
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct AnalyzerState {
    /// `byId`, in insertion order (the oldest first, which is what the eviction removes).
    by_id: Vec<(String, Arc<Value>)>,
    by_cache_key: HashMap<String, Arc<Value>>,
}

fn state() -> MutexGuard<'static, AnalyzerState> {
    static STATE: OnceLock<Mutex<AnalyzerState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(AnalyzerState::default())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn analysis_id_of(result: &Value) -> String {
    result.get("analysisId").and_then(Value::as_str).unwrap_or("").to_string()
}

fn cache_key_of(result: &Value) -> String {
    result.get("metadata").and_then(|metadata| metadata.get("cacheKey")).and_then(Value::as_str).unwrap_or("").to_string()
}

fn metadata_cache_key(metadata: &Value) -> String {
    metadata.get("cacheKey").and_then(Value::as_str).unwrap_or("").to_string()
}

/// `rememberAnalysis`: the result becomes the newest entry, and the oldest ones beyond the limit go.
fn remember_analysis(result: &Value) {
    let analysis_id = analysis_id_of(result);
    let cache_key = cache_key_of(result);
    let entry = Arc::new(result.clone());
    let mut guard = state();
    let state = &mut *guard;
    if let Some(replaced) = state.by_cache_key.get(&cache_key) {
        let replaced_id = analysis_id_of(replaced);
        state.by_id.retain(|(id, _)| *id != replaced_id);
    }
    state.by_id.retain(|(id, _)| *id != analysis_id);
    state.by_cache_key.remove(&cache_key);
    state.by_id.push((analysis_id, entry.clone()));
    state.by_cache_key.insert(cache_key, entry);
    while state.by_id.len() > ANALYSIS_CACHE_ENTRIES {
        let (_, oldest) = state.by_id.remove(0);
        let oldest_key = cache_key_of(&oldest);
        let same = state.by_cache_key.get(&oldest_key).is_some_and(|current| Arc::ptr_eq(current, &oldest));
        if same {
            state.by_cache_key.remove(&oldest_key);
        }
    }
}

fn cached_by_key(cache_key: &str) -> Option<Value> {
    state().by_cache_key.get(cache_key).map(|entry| (**entry).clone())
}

fn cached_by_id(analysis_id: &str) -> Option<Value> {
    state().by_id.iter().find(|(id, _)| id == analysis_id).map(|(_, entry)| (**entry).clone())
}

/// `ProbabilityAnalyzer.clearCaches`: releases the retained analysis results (the scan caches of the
/// TypeScript engine have no counterpart, a call scans afresh).
pub fn clear_caches() {
    let mut state = state();
    state.by_id.clear();
    state.by_cache_key.clear();
}

// ---------------------------------------------------------------------------------------------
// JSON helpers with the semantics of the TypeScript the code was ported from.
// ---------------------------------------------------------------------------------------------

/// A member that is present: a missing key and a `null` both read as `undefined`.
fn field<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.get(key).filter(|member| !member.is_null())
}

fn text<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    field(value, key).and_then(Value::as_str)
}

fn array<'v>(value: &'v Value, key: &str) -> &'v [Value] {
    field(value, key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

fn strings(values: &[Value]) -> Vec<String> {
    values.iter().filter_map(|value| value.as_str().map(str::to_string)).collect()
}

fn number(value: &Value, key: &str) -> Option<f64> {
    field(value, key).and_then(Value::as_f64)
}

/// A JavaScript number as JSON: whole values are integers, non-finite ones are `null`.
fn num(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
}

/// JavaScript has no integer type, so a whole float of an engine answer is written as an integer.
fn normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if number.is_f64() {
                if let Some(float) = number.as_f64() {
                    if float.is_finite() && float.fract() == 0.0 && float.abs() < 9_007_199_254_740_992.0 {
                        *value = Value::from(float as i64);
                    }
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_numbers),
        Value::Object(members) => members.values_mut().for_each(normalize_numbers),
        _ => {}
    }
}

/// One engine operation; its answer is the JSON payload.
fn call(op: &str, body: Map<String, Value>) -> ToolResult<Value> {
    let mut answer = call_op(op, Value::Object(body))?;
    normalize_numbers(&mut answer);
    Ok(answer)
}

fn outputs_of(request: &Value, default: &[&str]) -> Vec<String> {
    match field(request, "outputs").and_then(Value::as_array) {
        Some(items) => strings(items),
        None => default.iter().map(|output| (*output).to_string()).collect(),
    }
}

/// `ServiceError` helper for the inputs the service refuses.
fn refuse(code: &str, message: &str) -> ToolError {
    ToolError::new(code, message)
}

fn json_object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Game version (`verifyGameVersion`).
// ---------------------------------------------------------------------------------------------

/// `path.join(root, file)`: native separators.
fn join_native(root: &str, file: &str) -> String {
    let joined = Path::new(root).join(file).to_string_lossy().into_owned();
    if cfg!(windows) { joined.replace('/', "\\") } else { joined }
}

/// The message Node writes for a failed `readFile`, where the error kind says which.
fn read_error_message(error: &std::io::Error, path: &str) -> String {
    if Path::new(path).is_dir() {
        return "EISDIR: illegal operation on a directory, read".to_string();
    }
    match error.kind() {
        std::io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{path}'"),
        std::io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, open '{path}'"),
        _ => error.to_string(),
    }
}

/// `observedVersion?.match(/\(([a-z0-9]+)\)\s*$/iu)?.[1]?.toLowerCase()`.
fn observed_checksum(version: &str) -> Option<String> {
    let trimmed = version.trim_end_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    let inner = trimmed.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let token = &inner[open + 1..];
    (!token.is_empty() && token.chars().all(|ch| ch.is_ascii_alphanumeric())).then(|| token.to_ascii_lowercase())
}

// ---------------------------------------------------------------------------------------------
// The analysis state of a call.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyScope {
    Domain,
    Shared,
    None,
}

/// `SourceSelector`: what picks the weighted source on the engine.
#[derive(Clone)]
struct Selector {
    source: Option<Value>,
    candidate_pool: Value,
    adapter: Option<String>,
    custom_pool_manifest: Option<Value>,
    source_hash: Option<String>,
}

impl Selector {
    /// `selection` of `engine-analysis.ts`.
    fn body(&self, snapshot: &Snapshot) -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("files".into(), Value::Array(snapshot.wire_files()));
        body.insert("revision".into(), Value::from(snapshot.revision.clone()));
        if let Some(source) = &self.source {
            body.insert("source".into(), source.clone());
        }
        body.insert("candidatePool".into(), self.candidate_pool.clone());
        if let Some(adapter) = &self.adapter {
            body.insert("adapter".into(), Value::from(adapter.clone()));
        }
        if let Some(manifest) = &self.custom_pool_manifest {
            body.insert("customPoolManifest".into(), manifest.clone());
            if let Some(source_hash) = &self.source_hash {
                body.insert("sourceHash".into(), Value::from(source_hash.clone()));
            }
        }
        body
    }
}

/// What `analyzeUnstored` answers.
struct Analyzed {
    result: Value,
    surface: Value,
    selector: Selector,
    snapshot: Snapshot,
}

/// The `extra` argument of `buildResult`.
#[derive(Default)]
struct BuildExtra {
    sweep: Option<Value>,
    simulation: Option<Vec<Value>>,
    sequence: Option<Value>,
    comparison: Option<Value>,
    unresolved: Option<Vec<Value>>,
    acceptance_bands: Option<Vec<Value>>,
    diagnostic_thresholds: Option<Value>,
    diagnostics: Vec<Value>,
}

impl BuildExtra {
    /// The acceptance bands and thresholds a request declares.
    fn of_request(request: &Value) -> BuildExtra {
        BuildExtra {
            acceptance_bands: field(request, "acceptanceBands").and_then(Value::as_array).cloned(),
            diagnostic_thresholds: field(request, "diagnosticThresholds").cloned(),
            ..BuildExtra::default()
        }
    }
}

/// `sort((left, right) => difference || left.id.localeCompare(right.id))`.
fn by_difference_then_id(difference: f64, left: &str, right: &str) -> Ordering {
    if difference != 0.0 && !difference.is_nan() { if difference < 0.0 { Ordering::Less } else { Ordering::Greater } } else { locale_compare(left, right) }
}

/// The checks of `probabilityAnalysisResultSchema` that a stored analysis result must pass to be read
/// back: the strict key set, the enums and the typed members the service reads.
fn analysis_result_shape(value: &Value) -> bool {
    const KEYS: [&str; 15] = [
        "schemaVersion",
        "status",
        "operation",
        "analysisId",
        "metadata",
        "adapter",
        "scenarios",
        "prevalenceAggregate",
        "diagnostics",
        "unresolved",
        "sweep",
        "simulation",
        "sequence",
        "comparison",
        "resources",
    ];
    const STATUSES: [&str; 5] = ["complete", "partial", "blocked", "cancelled", "stale"];
    const OPERATIONS: [&str; 7] = ["inspect", "evaluate", "sweep", "simulate", "sequence", "compare", "render"];
    const METADATA_TEXTS: [&str; 10] = [
        "workspaceId",
        "workspaceIdentity",
        "sourceRevision",
        "sourceHash",
        "scenarioHash",
        "candidatePoolHash",
        "gameVersion",
        "adapterId",
        "adapterVersion",
        "numericalPrecision",
    ];
    let Some(object) = value.as_object() else { return false };
    if object.keys().any(|key| !KEYS.contains(&key.as_str())) {
        return false;
    }
    let Some(metadata) = object.get("metadata").and_then(Value::as_object) else { return false };
    let metadata_ok = METADATA_TEXTS.iter().all(|key| metadata.get(*key).is_some_and(Value::is_string))
        && metadata.get("cacheKey").is_some_and(Value::is_string)
        && metadata.get("gameVersionVerification").is_some_and(Value::is_object);
    metadata_ok
        && object.get("schemaVersion") == Some(&json!("1.0"))
        && object.get("status").and_then(Value::as_str).is_some_and(|status| STATUSES.contains(&status))
        && object.get("operation").and_then(Value::as_str).is_some_and(|operation| OPERATIONS.contains(&operation))
        && object.get("analysisId").is_some_and(Value::is_string)
        && object.get("adapter").is_some_and(Value::is_object)
        && ["scenarios", "diagnostics", "unresolved", "resources"].iter().all(|key| object.get(*key).is_some_and(Value::is_array))
}

/// The probability analyzer of one tool call: `ProbabilityAnalyzer`.
pub struct Analyzer<'a> {
    ctx: &'a ToolCtx,
}

impl<'a> Analyzer<'a> {
    pub fn new(ctx: &'a ToolCtx) -> Self {
        Analyzer { ctx }
    }

    fn workspace_id(&self) -> &str {
        self.ctx.workspace_id()
    }

    /// `retainedAnalysis`: an analysis restored from its stored JSON artifact.
    fn retained_analysis(&self, request: &Value) -> ToolResult<Value> {
        let analysis_id = text(request, "analysisId").unwrap_or("");
        let wanted = format!("{analysis_id}.json");
        let candidates: Vec<_> = store::list(self.ctx)?.into_iter().filter(|artifact| artifact.name == wanted).collect();
        for artifact in candidates {
            let bytes = match store::read_logical(self.ctx, &artifact.uri, "application/json", 134_217_728, 2_048) {
                Ok(bytes) => bytes,
                Err(error) => {
                    if error.code == "ARTIFACT_WORKSPACE_MISMATCH" {
                        return Err(error);
                    }
                    continue;
                }
            };
            let Ok(result) = serde_json::from_slice::<Value>(&bytes) else { continue };
            if !analysis_result_shape(&result) {
                continue;
            }
            let same_workspace = result.get("metadata").and_then(|metadata| metadata.get("workspaceId")).and_then(Value::as_str) == Some(self.workspace_id());
            if text(&result, "analysisId") != Some(analysis_id) || !same_workspace || text(&result, "operation") == Some("render") {
                continue;
            }
            remember_analysis(&result);
            return Ok(result);
        }
        Err(ToolError::with_details(
            "PROBABILITY_ANALYSIS_NOT_CACHED",
            "Render requires a retained analysis ID from this authorized workspace",
            json!({ "analysisId": analysis_id }),
        ))
    }

    /// `scan`: the workspace files the analysis reads.
    fn scan(&self, source_paths: &[String], empty_scope: EmptyScope) -> ToolResult<Snapshot> {
        let patterns = if !source_paths.is_empty() {
            probability_domain_scan_patterns(&self.ctx.registration_roots, source_paths)?
        } else {
            match empty_scope {
                EmptyScope::Domain => probability_domain_scan_patterns(&self.ctx.registration_roots, &[])?,
                EmptyScope::Shared => probability_shared_definition_patterns(),
                EmptyScope::None => Vec::new(),
            }
        };
        scan_workspace(self.ctx, &patterns)
    }

    /// `verifyGameVersion`: the installed game identity, read from `launcher-settings.json`.
    fn verify_game_version(&self, adapter: &str) -> Value {
        let game_root = match &self.ctx.workspace.game_root {
            Some(root) if adapter != "custom_weighted_pool" => root.clone(),
            _ => return json!({ "status": "adapter_target_only", "adapterTarget": VERIFIED_GAME_VERSION }),
        };
        let source_path = join_native(&game_root, "launcher-settings.json");
        let unknown =
            |reason: String| json!({ "status": "version_unknown", "adapterTarget": VERIFIED_GAME_VERSION, "sourcePath": source_path, "reason": reason });
        let bytes = match std::fs::read(&source_path) {
            Ok(bytes) => bytes,
            Err(error) => return unknown(read_error_message(&error, &source_path)),
        };
        let content = String::from_utf8_lossy(&bytes);
        let parsed: Value = match serde_json::from_str(&content) {
            Ok(parsed) => parsed,
            Err(error) => return unknown(error.to_string()),
        };
        // `typeof parsed !== 'object' || parsed === null`: an array is an object in JavaScript.
        if !parsed.is_object() && !parsed.is_array() {
            return unknown("launcher-settings.json does not contain a version object".to_string());
        }
        let observed_version = parsed.get("version").and_then(Value::as_str);
        let observed_raw_version = parsed.get("rawVersion").and_then(Value::as_str);
        let (Some(observed_version), Some(observed_raw_version)) = (observed_version, observed_raw_version) else {
            return unknown("launcher-settings.json is missing version or rawVersion".to_string());
        };
        let checksum = observed_checksum(observed_version);
        // Any installed version is analyzed with the documented rules; the observed identity is
        // recorded so a result can be traced to the game it describes.
        let verified = observed_raw_version == VERIFIED_GAME_RAW_VERSION && checksum.as_deref() == Some(VERIFIED_GAME_CHECKSUM);
        let mut verification = Map::new();
        verification.insert("status".into(), Value::from(if verified { "workspace_verified" } else { "workspace_observed" }));
        verification.insert("adapterTarget".into(), Value::from(VERIFIED_GAME_VERSION));
        verification.insert("sourcePath".into(), Value::from(source_path.clone()));
        verification.insert("observedVersion".into(), Value::from(observed_version));
        verification.insert("observedRawVersion".into(), Value::from(observed_raw_version));
        if let Some(checksum) = checksum {
            verification.insert("observedChecksum".into(), Value::from(checksum));
        }
        Value::Object(verification)
    }

    /// `metadata`: the identity of a result and its cache key.
    fn metadata(
        &self,
        snapshot: &Snapshot,
        surface: &Value,
        scenario_set: &Value,
        candidate_pool: &Value,
        verification: &Value,
        extra: &Map<String, Value>,
    ) -> Value {
        let scenario_hash = hash_canonical(scenario_set);
        let candidate_pool_hash = hash_canonical(candidate_pool);
        let adapter = surface.get("adapter").cloned().unwrap_or(Value::Null);
        let cache_key = hash_canonical(&json!({
            "workspaceIdentity": self.ctx.workspace.workspace_identity,
            "sourceRevision": snapshot.revision,
            "sourceHash": surface.get("sourceHash").cloned().unwrap_or(Value::Null),
            "scenarioHash": scenario_hash,
            "candidatePoolHash": candidate_pool_hash,
            "adapter": adapter,
            "gameVersionVerification": verification,
            "extra": Value::Object(extra.clone()),
        }));
        let mut metadata = Map::new();
        metadata.insert("workspaceId".into(), Value::from(self.workspace_id()));
        metadata.insert("workspaceIdentity".into(), Value::from(self.ctx.workspace.workspace_identity.clone()));
        if let Some(scope) = extra.get("sourceScope").filter(|scope| scope.is_string()) {
            metadata.insert("sourceScope".into(), scope.clone());
        }
        if let Some(paths) = extra.get("sourcePaths").and_then(Value::as_array).filter(|paths| !paths.is_empty()) {
            metadata.insert("sourcePaths".into(), Value::Array(paths.clone()));
        }
        metadata.insert("sourceRevision".into(), Value::from(snapshot.revision.clone()));
        metadata.insert("sourceHash".into(), surface.get("sourceHash").cloned().unwrap_or(Value::Null));
        metadata.insert("scenarioHash".into(), Value::from(scenario_hash));
        metadata.insert("candidatePoolHash".into(), Value::from(candidate_pool_hash));
        metadata.insert("gameVersion".into(), adapter.get("gameVersion").cloned().unwrap_or(Value::Null));
        metadata.insert("gameVersionVerification".into(), verification.clone());
        metadata.insert("adapterId".into(), adapter.get("id").cloned().unwrap_or(Value::Null));
        metadata.insert("adapterVersion".into(), adapter.get("version").cloned().unwrap_or(Value::Null));
        if let Some(metrics) = extra.get("requestedMetrics").filter(|metrics| metrics.is_array()) {
            metadata.insert("requestedMetrics".into(), metrics.clone());
        }
        if let Some(seed) = extra.get("seed").filter(|seed| seed.is_number()) {
            metadata.insert("seed".into(), seed.clone());
        }
        if let Some(samples) = extra.get("samples").filter(|samples| samples.is_number()) {
            metadata.insert("samples".into(), samples.clone());
        }
        metadata.insert(
            "numericalPrecision".into(),
            Value::from("exact bigint rationals for finite source arithmetic; IEEE-754 for hazards, distributions, and sampled summaries"),
        );
        metadata.insert("cacheKey".into(), Value::from(cache_key));
        Value::Object(metadata)
    }

    /// `buildResult`.
    fn build_result(&self, operation: &str, metadata: &Value, surface: &Value, scenarios: Vec<Value>, extra: BuildExtra) -> Value {
        let mut unresolved_all: Vec<Value> = array(surface, "unsupported").to_vec();
        for scenario in &scenarios {
            unresolved_all.extend(array(scenario, "unresolved").iter().cloned());
        }
        if let Some(items) = &extra.unresolved {
            unresolved_all.extend(items.iter().cloned());
        }
        let unresolved = deduplicate_unresolved(unresolved_all);
        let cache_key = metadata_cache_key(&metadata);
        let analysis_id = format!("probability-{}", cache_key.chars().take(24).collect::<String>());
        let requested_metrics: Option<Vec<String>> = field(metadata, "requestedMetrics").and_then(Value::as_array).map(|metrics| strings(metrics));
        let options = DiagnosticOptions {
            requested_metrics: requested_metrics.as_deref(),
            sweep: extra.sweep.as_ref(),
            simulation: extra.simulation.as_deref(),
            acceptance_bands: extra.acceptance_bands.as_deref(),
            diagnostic_thresholds: extra.diagnostic_thresholds.as_ref(),
            unresolved: extra.unresolved.as_deref(),
        };
        let mut diagnostics = diagnostics_for(&scenarios, surface, &options);
        diagnostics.extend(game_version_diagnostics(metadata.get("gameVersionVerification").unwrap_or(&Value::Null)));
        diagnostics.extend(extra.diagnostics.iter().cloned());
        let prevalence_aggregate = prevalence_aggregate(&scenarios);
        let mut result = Map::new();
        result.insert("schemaVersion".into(), Value::from("1.0"));
        result.insert("status".into(), Value::from(result_status(&unresolved)));
        result.insert("operation".into(), Value::from(operation));
        result.insert("analysisId".into(), Value::from(analysis_id));
        result.insert("metadata".into(), metadata.clone());
        result.insert("adapter".into(), surface.get("adapter").cloned().unwrap_or(Value::Null));
        result.insert("scenarios".into(), Value::Array(scenarios));
        if let Some(aggregate) = prevalence_aggregate {
            result.insert("prevalenceAggregate".into(), aggregate);
        }
        result.insert("diagnostics".into(), Value::Array(diagnostics));
        result.insert("unresolved".into(), Value::Array(unresolved));
        if let Some(sweep) = extra.sweep {
            result.insert("sweep".into(), sweep);
        }
        if let Some(simulation) = extra.simulation {
            result.insert("simulation".into(), Value::Array(simulation));
        }
        if let Some(sequence) = extra.sequence {
            result.insert("sequence".into(), sequence);
        }
        if let Some(comparison) = extra.comparison {
            result.insert("comparison".into(), comparison);
        }
        result.insert("resources".into(), json!([]));
        Value::Object(result)
    }

    /// `store`: writes the result JSON and its visuals as artifacts and answers the result with its
    /// resource links, or the retained result when the same analysis is still stored.
    fn store_result(&self, result: Value, outputs: &[String], include_html: bool) -> ToolResult<Value> {
        let visuals = visual_outputs(Some(outputs));
        if let Some(cached) = cached_by_key(&cache_key_of(&result)) {
            if cached.get("operation") == result.get("operation") && cached.get("status") == result.get("status") && visuals.is_empty() {
                let uris: Vec<String> = array(&cached, "resources").iter().filter_map(|resource| text(resource, "uri").map(str::to_string)).collect();
                if store::available(self.ctx, &uris)? {
                    return Ok(cached);
                }
            }
        }
        let metadata = result.get("metadata").cloned().unwrap_or(Value::Null);
        let adapter = result.get("adapter").cloned().unwrap_or(Value::Null);
        let provenance = json!({
            "kind": "probability-analysis",
            "toolVersion": PACKAGE_VERSION,
            "schemaVersion": "probability-analysis.v1",
            "sourceHashes": { "aggregate": metadata.get("sourceHash").cloned().unwrap_or(Value::Null) },
            "metadata": {
                "analysisId": result.get("analysisId").cloned().unwrap_or(Value::Null),
                "operation": result.get("operation").cloned().unwrap_or(Value::Null),
                "adapterId": adapter.get("id").cloned().unwrap_or(Value::Null),
                "adapterVersion": adapter.get("version").cloned().unwrap_or(Value::Null),
                "scenarioHash": metadata.get("scenarioHash").cloned().unwrap_or(Value::Null),
                "candidatePoolHash": metadata.get("candidatePoolHash").cloned().unwrap_or(Value::Null),
            },
        });
        let rendered = render_probability_result(&result, &visuals, include_html, &provenance)?;
        let mut writes = vec![store::write(
            &format!("{}.json", analysis_id_of(&result)),
            "application/json",
            format!("{}\n", canonical_json(&result_without_resources(&result))).into_bytes(),
            provenance.clone(),
            Some("Authoritative AI and MTTH scenario analysis JSON"),
        )];
        writes.extend(rendered.writes);
        let links = store::put_logical(self.ctx, &writes)?;
        let mut complete = result;
        if let Value::Object(object) = &mut complete {
            object.insert("resources".into(), Value::Array(links.iter().map(store::public_link).collect()));
        }
        if text(&complete, "operation") != Some("render") {
            remember_analysis(&complete);
        }
        Ok(complete)
    }

    /// The artifact of an inspection report, written under its source hash.
    fn store_inspection(&self, report: &Value, source_hash: &str, description: &str) -> ToolResult<Value> {
        let artifact = store::put_one(
            self.ctx,
            store::write(
                &format!("probability-inspect-{}.json", source_hash.chars().take(12).collect::<String>()),
                "application/json",
                format!("{}\n", canonical_json(report)).into_bytes(),
                json!({
                    "kind": "probability-inspection",
                    "toolVersion": PACKAGE_VERSION,
                    "schemaVersion": "probability-inspection.v2",
                    "sourceHashes": { "aggregate": source_hash },
                }),
                Some(description),
            ),
        )?;
        Ok(store::public_link(&artifact))
    }

    /// `ProbabilityAnalyzer.inspect`: request `{ adapter?, source?, candidatePool?, customPoolManifest? }`.
    pub fn inspect(&self, request: &Value) -> ToolResult<Value> {
        let adapter = text(request, "adapter");
        let source = field(request, "source");
        let candidate_pool: Value = field(request, "candidatePool").cloned().unwrap_or_else(|| json!([]));
        let candidate_pool_ids: Vec<String> = strings(candidate_pool.as_array().map(Vec::as_slice).unwrap_or(&[]));
        let custom_pool_manifest = field(request, "customPoolManifest");
        let adapters = serde_json::to_value(probability_adapters()).unwrap_or(Value::Null);
        if source.is_none() && custom_pool_manifest.is_none() {
            return Ok(json!({ "adapters": adapters, "artifacts": [], "filesScanned": [] }));
        }
        if custom_pool_manifest.is_some() && source.is_some() {
            return Err(refuse("PROBABILITY_INPUT_AMBIGUOUS", "Provide either source or customPoolManifest for inspection"));
        }
        if custom_pool_manifest.is_some() && adapter.is_some_and(|adapter| adapter != "custom_weighted_pool") {
            return Err(refuse("PROBABILITY_ADAPTER_MISMATCH", "customPoolManifest inspection requires adapter custom_weighted_pool"));
        }
        let source_paths: Vec<String> = source
            .map(|source| ["path", "snapshotPath"].iter().filter_map(|key| text(source, key).map(str::to_string)).collect::<Vec<String>>())
            .unwrap_or_default();
        let scope = match source {
            None => EmptyScope::None,
            Some(source) if field(source, "inlineClausewitz").is_none() => EmptyScope::Domain,
            Some(_) => EmptyScope::Shared,
        };
        let snapshot = self.scan(&source_paths, scope)?;
        if let Some(manifest) = custom_pool_manifest {
            let surface = custom_surface(manifest, &snapshot.revision);
            let verification = self.verify_game_version("custom_weighted_pool");
            let report = json!({
                "schemaVersion": "probability-inspection.v2",
                "workspaceId": self.workspace_id(),
                "surface": surface_report(&surface, &verification),
            });
            let source_hash = text(&surface, "sourceHash").unwrap_or("").to_string();
            let link = self.store_inspection(&report, &source_hash, "Declared custom weighted-pool inventory")?;
            return Ok(json!({ "adapters": adapters, "surface": report["surface"], "artifacts": [link], "filesScanned": [] }));
        }
        let source = source.cloned().unwrap_or(Value::Null);
        let identifier_given = field(&source, "identifier").is_some();
        let store_discovery = |inventory: &Value, reason: &str| -> ToolResult<Value> {
            let available: Vec<Value> =
                array(inventory, "adapters").iter().filter(|entry| number(entry, "candidateCount").is_some_and(|count| count > 0.0)).cloned().collect();
            let count = |entry: &Value, key: &str| number(entry, key).unwrap_or(0.0);
            let matching_identifier: Vec<&Value> = available.iter().filter(|entry| identifier_given && count(entry, "identifierMatchCount") > 0.0).collect();
            let matching_pool: Vec<&Value> =
                available.iter().filter(|entry| !candidate_pool_ids.is_empty() && count(entry, "candidatePoolMatchCount") > 0.0).collect();
            let requested = available.iter().find(|entry| adapter.is_some() && text(entry, "adapterId") == adapter);
            let mut ranked: Vec<&Value> = if !matching_identifier.is_empty() {
                matching_identifier
            } else if !matching_pool.is_empty() {
                matching_pool
            } else {
                match requested {
                    None => available.iter().collect(),
                    Some(requested) => vec![requested],
                }
            };
            ranked.sort_by(|left, right| {
                let by = |key: &str| count(right, key).partial_cmp(&count(left, key)).unwrap_or(Ordering::Equal);
                by("identifierMatchCount")
                    .then_with(|| by("candidatePoolMatchCount"))
                    .then_with(|| by("candidateCount"))
                    .then_with(|| compare_code_units(text(left, "adapterId").unwrap_or(""), text(right, "adapterId").unwrap_or("")))
            });
            let suggested = ranked.first().copied();
            let mut discovery = Map::new();
            if let Some(adapter) = adapter {
                discovery.insert("requestedAdapter".into(), Value::from(adapter));
            }
            discovery.insert("reason".into(), Value::from(reason));
            discovery.insert("sourceRevision".into(), inventory.get("sourceRevision").cloned().unwrap_or(Value::Null));
            discovery.insert("sourceHash".into(), inventory.get("sourceHash").cloned().unwrap_or(Value::Null));
            discovery.insert("availableAdapters".into(), Value::Array(available.clone()));
            if let Some(suggested) = suggested {
                discovery.insert("suggestedAdapter".into(), suggested.get("adapterId").cloned().unwrap_or(Value::Null));
            }
            discovery.insert("exampleCandidateIds".into(), suggested.and_then(|entry| entry.get("exampleCandidateIds").cloned()).unwrap_or_else(|| json!([])));
            let discovery = Value::Object(discovery);
            let report = json!({
                "schemaVersion": "probability-inspection.v2",
                "workspaceId": self.workspace_id(),
                "discovery": discovery,
            });
            let source_hash = text(inventory, "sourceHash").unwrap_or("").to_string();
            let link = self.store_inspection(&report, &source_hash, "Weighted-source adapter inventory and candidate examples")?;
            Ok(json!({
                "adapters": adapters,
                "discovery": report["discovery"],
                "artifacts": [link],
                "filesScanned": inventory.get("filesScanned").cloned().unwrap_or_else(|| json!([])),
            }))
        };
        let inventory_body = || {
            let mut body = Map::new();
            body.insert("files".into(), Value::Array(snapshot.wire_files()));
            body.insert("revision".into(), Value::from(snapshot.revision.clone()));
            body.insert("source".into(), source.clone());
            body.insert("candidatePool".into(), candidate_pool.clone());
            body
        };
        let Some(adapter) = adapter else {
            let inventory = call("probability.inventory", inventory_body())?;
            let any = array(&inventory, "adapters").iter().any(|entry| number(entry, "candidateCount").is_some_and(|count| count > 0.0));
            return store_discovery(&inventory, if any { "source_inventory" } else { "no_weighted_surfaces" });
        };
        let verification = self.verify_game_version(adapter);
        let mut surface_body = inventory_body();
        surface_body.insert("adapter".into(), Value::from(adapter));
        let surface = match call("probability.surface", surface_body) {
            Ok(answer) => answer.get("surface").cloned().unwrap_or(Value::Null),
            Err(error) => {
                if error.code != "PROBABILITY_SURFACE_EMPTY" && error.code != "PROBABILITY_IDENTIFIER_NOT_FOUND" {
                    return Err(error);
                }
                let inventory = call("probability.inventory", inventory_body())?;
                let entries = array(&inventory, "adapters");
                let requested = entries.iter().find(|entry| text(entry, "adapterId") == Some(adapter));
                let reason = if error.code == "PROBABILITY_IDENTIFIER_NOT_FOUND" {
                    "identifier_not_found"
                } else if requested.is_some_and(|requested| {
                    number(requested, "candidateCount").unwrap_or(0.0) > 0.0 && number(requested, "candidatePoolMatchCount").unwrap_or(0.0) == 0.0
                }) && !candidate_pool_ids.is_empty()
                {
                    "candidate_pool_not_found"
                } else if entries.iter().all(|entry| number(entry, "candidateCount").unwrap_or(0.0) == 0.0) {
                    "no_weighted_surfaces"
                } else {
                    "requested_adapter_empty"
                };
                return store_discovery(&inventory, reason);
            }
        };
        let report = json!({
            "schemaVersion": "probability-inspection.v2",
            "workspaceId": self.workspace_id(),
            "surface": surface_report(&surface, &verification),
        });
        let source_hash = text(&surface, "sourceHash").unwrap_or("").to_string();
        let link = self.store_inspection(&report, &source_hash, "Discovered weighted surfaces and adapter capabilities")?;
        Ok(json!({
            "adapters": adapters,
            "surface": report["surface"],
            "artifacts": [link],
            "filesScanned": surface.get("filesScanned").cloned().unwrap_or_else(|| json!([])),
        }))
    }

    /// `analyzeUnstored`: the analysis of a request as a result that is not stored yet.
    fn analyze_unstored(&self, operation: &str, request: &Value, extra: Map<String, Value>) -> ToolResult<Analyzed> {
        let scenario_set = request.get("scenarioSet").cloned().unwrap_or(Value::Null);
        if text(&scenario_set, "workspaceId").is_some_and(|workspace_id| workspace_id != self.workspace_id()) {
            return Err(refuse("PROBABILITY_SCENARIO_WORKSPACE_MISMATCH", "Scenario set belongs to a different workspace"));
        }
        let manifest = field(request, "customPoolManifest");
        let source = field(request, "source");
        let using_manifest = manifest.is_some();
        if using_manifest != source.is_none() {
            return Err(refuse("PROBABILITY_INPUT_AMBIGUOUS", "Provide exactly one source or customPoolManifest"));
        }
        let requested_adapter = text(request, "adapter");
        if using_manifest && requested_adapter.is_some_and(|adapter| adapter != "custom_weighted_pool") {
            return Err(refuse("PROBABILITY_ADAPTER_MISMATCH", "customPoolManifest requires the custom_weighted_pool adapter"));
        }
        let source_paths: Vec<String> = source
            .map(|source| ["path", "snapshotPath"].iter().filter_map(|key| text(source, key).map(str::to_string)).collect::<Vec<String>>())
            .unwrap_or_default();
        let scope = if using_manifest {
            EmptyScope::None
        } else if source.is_some_and(|source| field(source, "inlineClausewitz").is_none()) {
            EmptyScope::Domain
        } else {
            EmptyScope::Shared
        };
        let snapshot = self.scan(&source_paths, scope)?;
        let request_pool: Value = field(request, "candidatePool").cloned().unwrap_or_else(|| json!([]));
        let source_selector = Selector {
            source: source.cloned(),
            candidate_pool: request_pool.clone(),
            adapter: requested_adapter.map(str::to_string),
            custom_pool_manifest: None,
            source_hash: None,
        };
        let resolved: Option<Value> = if using_manifest { None } else { Some(call("probability.surface", source_selector.body(&snapshot))?) };
        let resolved_adapter: String = match &resolved {
            None => "custom_weighted_pool".to_string(),
            Some(resolved) => text(resolved, "adapter").unwrap_or("").to_string(),
        };
        let verification = self.verify_game_version(&resolved_adapter);
        let surface: Value = match (manifest, &resolved) {
            (Some(manifest), _) => custom_surface(manifest, &snapshot.revision),
            (None, Some(resolved)) => resolved.get("surface").cloned().unwrap_or(Value::Null),
            (None, None) => Value::Null,
        };
        let surface_source_hash = text(&surface, "sourceHash").map(str::to_string);
        let selector = match manifest {
            Some(manifest) => Selector {
                source: None,
                candidate_pool: json!([]),
                adapter: None,
                custom_pool_manifest: Some(manifest.clone()),
                source_hash: surface_source_hash,
            },
            None => Selector { adapter: Some(resolved_adapter.clone()), ..source_selector },
        };
        let candidate_pool: Value = match manifest {
            Some(manifest) => Value::Array(array(manifest, "candidates").iter().map(|candidate| candidate.get("id").cloned().unwrap_or(Value::Null)).collect()),
            None => request_pool,
        };
        let mut metadata_extra = Map::new();
        metadata_extra.insert("operation".into(), Value::from(operation));
        let source_scope = if source.is_some_and(|source| field(source, "path").is_some()) {
            "file"
        } else if source.is_some_and(|source| field(source, "inlineClausewitz").is_some()) {
            "shared"
        } else if source.is_some() {
            "domain"
        } else {
            "none"
        };
        metadata_extra.insert("sourceScope".into(), Value::from(source_scope));
        let paths: Vec<Value> = match source.and_then(|source| text(source, "path")) {
            None => Vec::new(),
            Some(path) => vec![Value::from(path)],
        };
        metadata_extra.insert("sourcePaths".into(), Value::Array(paths));
        for (key, request_key) in [
            ("horizonDays", "horizonDays"),
            ("requestedMetrics", "metrics"),
            ("acceptanceBands", "acceptanceBands"),
            ("diagnosticThresholds", "diagnosticThresholds"),
        ] {
            if let Some(value) = field(request, request_key) {
                metadata_extra.insert(key.into(), value.clone());
            }
        }
        for (key, value) in extra {
            metadata_extra.insert(key, value);
        }
        let metadata = self.metadata(&snapshot, &surface, &scenario_set, &candidate_pool, &verification, &metadata_extra);
        if let Some(cached) = cached_by_key(&metadata_cache_key(&metadata)) {
            return Ok(Analyzed { result: cached, surface, selector, snapshot });
        }
        let scenarios: Vec<Value> = match manifest {
            Some(manifest) => {
                let mut body = Map::new();
                body.insert("manifest".into(), manifest.clone());
                body.insert("scenarioSet".into(), scenario_set.clone());
                body.insert("sourceRevision".into(), Value::from(snapshot.revision.clone()));
                body.insert("sourceHash".into(), surface.get("sourceHash").cloned().unwrap_or(Value::Null));
                array(&call("probability.custom_pool", body)?, "scenarios").to_vec()
            }
            None => {
                let mut body = selector.body(&snapshot);
                body.insert("scenarios".into(), Value::Array(array(&scenario_set, "scenarios").to_vec()));
                if let Some(horizon_days) = field(request, "horizonDays") {
                    body.insert("horizonDays".into(), horizon_days.clone());
                }
                array(&call("probability.evaluate", body)?, "scenarios").to_vec()
            }
        };
        let result = self.build_result(operation, &metadata, &surface, scenarios, BuildExtra::of_request(request));
        Ok(Analyzed { result, surface, selector, snapshot })
    }

    pub fn evaluate(&self, request: &Value) -> ToolResult<Value> {
        let analyzed = self.analyze_unstored("evaluate", request, Map::new())?;
        self.store_result(analyzed.result, &outputs_of(request, &["json"]), false)
    }

    pub fn sweep(&self, request: &Value) -> ToolResult<Value> {
        let sweep_request = field(request, "sweep").cloned();
        let mut extra = Map::new();
        if let Some(sweep) = &sweep_request {
            extra.insert("sweep".into(), sweep.clone());
        }
        let analyzed = self.analyze_unstored("sweep", request, extra)?;
        let outputs = outputs_of(request, &["json", "sensitivity"]);
        if text(&analyzed.result, "operation") == Some("sweep") && field(&analyzed.result, "sweep").is_some() {
            return self.store_result(analyzed.result, &outputs, false);
        }
        let scenario_set = request.get("scenarioSet").cloned().unwrap_or(Value::Null);
        let mut body = analyzed.selector.body(&analyzed.snapshot);
        body.insert("scenarios".into(), Value::Array(array(&scenario_set, "scenarios").to_vec()));
        for (key, value) in sweep_request.as_ref().map(json_object).unwrap_or_default() {
            body.insert(key, value);
        }
        let outcome = call("probability.sweep", body)?;
        let sweep = outcome.get("sweep").cloned().unwrap_or(Value::Null);
        let defaulted_ranges = outcome.get("defaultedRanges").cloned().unwrap_or_else(|| json!([]));
        let mut build = BuildExtra::of_request(request);
        build.sweep = Some(sweep);
        if !defaulted_ranges.as_array().is_some_and(Vec::is_empty) {
            build.diagnostics.push(json!({
                "code": "PROBABILITY_SWEEP_RANGE_DEFAULTED",
                "severity": "info",
                "category": "configuration",
                "message": "No range or alternatives were declared for some sweep paths, so the requested steps were spread from zero to twice the current value; declare uncertainInputs to choose the range",
                "details": { "ranges": defaulted_ranges },
            }));
        }
        let metadata = analyzed.result.get("metadata").cloned().unwrap_or(Value::Null);
        let scenarios = array(&analyzed.result, "scenarios").to_vec();
        let result = self.build_result("sweep", &metadata, &analyzed.surface, scenarios, build);
        self.store_result(result, &outputs, false)
    }

    pub fn simulate(&self, request: &Value) -> ToolResult<Value> {
        let sampling_method = text(request, "samplingMethod").unwrap_or("latin_hypercube").to_string();
        let mut extra = Map::new();
        for key in ["samples", "seed", "confidenceLevel"] {
            if let Some(value) = field(request, key) {
                extra.insert(key.into(), value.clone());
            }
        }
        extra.insert("samplingMethod".into(), Value::from(sampling_method.clone()));
        let analyzed = self.analyze_unstored("simulate", request, extra)?;
        let outputs = outputs_of(request, &["json", "matrix"]);
        if text(&analyzed.result, "operation") == Some("simulate") && field(&analyzed.result, "simulation").is_some() {
            return self.store_result(analyzed.result, &outputs, false);
        }
        let scenario_set = request.get("scenarioSet").cloned().unwrap_or(Value::Null);
        let request_scenarios = array(&scenario_set, "scenarios");
        let thresholds = resolved_thresholds(field(request, "diagnosticThresholds"));
        let mut body = analyzed.selector.body(&analyzed.snapshot);
        body.insert("scenarios".into(), Value::Array(request_scenarios.to_vec()));
        for key in ["samples", "seed", "confidenceLevel"] {
            if let Some(value) = field(request, key) {
                body.insert(key.into(), value.clone());
            }
        }
        body.insert("samplingMethod".into(), Value::from(sampling_method));
        body.insert("rareOutcomeMinimumObservations".into(), thresholds.get("rareOutcomeMinimumObservations").cloned().unwrap_or(Value::Null));
        let simulation = call("probability.simulate", body)?;
        let summaries = array(&simulation, "summaries").to_vec();
        let simulation_unresolved = array(&simulation, "unresolved").to_vec();
        let scenarios: Vec<Value> = array(&analyzed.result, "scenarios")
            .iter()
            .enumerate()
            .map(|(scenario_index, scenario)| merge_simulation(scenario, scenario_index, &summaries, request_scenarios))
            .collect();
        let mut build = BuildExtra::of_request(request);
        build.simulation = Some(summaries);
        build.unresolved = Some(simulation_unresolved);
        let metadata = analyzed.result.get("metadata").cloned().unwrap_or(Value::Null);
        let result = self.build_result("simulate", &metadata, &analyzed.surface, scenarios, build);
        self.store_result(result, &outputs, false)
    }

    pub fn sequence(&self, request: &Value) -> ToolResult<Value> {
        let snapshot = self.scan(&[], EmptyScope::None)?;
        let manifest = request.get("customPoolManifest").cloned().unwrap_or(Value::Null);
        let surface = custom_surface(&manifest, &snapshot.revision);
        let verification = self.verify_game_version("custom_weighted_pool");
        let scenario_set = request.get("scenarioSet").cloned().unwrap_or(Value::Null);
        let candidate_pool = Value::Array(array(&manifest, "candidates").iter().map(|candidate| candidate.get("id").cloned().unwrap_or(Value::Null)).collect());
        let mut extra = Map::new();
        extra.insert("operation".into(), Value::from("sequence"));
        extra.insert("manifest".into(), manifest.clone());
        for key in ["horizonDays", "maxSteps", "samples", "seed", "confidenceLevel", "acceptanceBands", "diagnosticThresholds"] {
            if let Some(value) = field(request, key) {
                extra.insert(key.into(), value.clone());
            }
        }
        let metadata = self.metadata(&snapshot, &surface, &scenario_set, &candidate_pool, &verification, &extra);
        if let Some(cached) = cached_by_key(&metadata_cache_key(&metadata)) {
            return Ok(cached);
        }
        let Some(scenario) = array(&scenario_set, "scenarios").first().cloned() else {
            return Err(refuse("PROBABILITY_SCENARIO_REQUIRED", "Sequence analysis requires one scenario"));
        };
        let mut body = Map::new();
        body.insert("manifest".into(), manifest.clone());
        body.insert("scenario".into(), scenario.clone());
        for key in ["horizonDays", "maxSteps", "samples", "seed", "confidenceLevel"] {
            if let Some(value) = field(request, key) {
                body.insert(key.into(), value.clone());
            }
        }
        let outcome = call("probability.sequence", body)?;
        let summary = outcome.get("summary").cloned().unwrap_or(Value::Null);
        let unresolved = array(&outcome, "unresolved").to_vec();
        let support_level = match text(&summary, "method") {
            Some("seeded_monte_carlo") => "sampled",
            Some("bounded_beam") => "bounded",
            _ => "exact",
        };
        let surface_candidates = array(&surface, "candidates");
        let mut candidates = Vec::new();
        for candidate in array(&manifest, "candidates") {
            let id = candidate.get("id").cloned().unwrap_or(Value::Null);
            let provenance = surface_candidates
                .iter()
                .find(|item| item.get("id") == Some(&id))
                .and_then(|item| item.get("provenance").cloned())
                .ok_or_else(|| ToolError::new("INTERNAL", "A sequence candidate has no surface entry"))?;
            let weight = candidate.get("weight");
            let raw_value = match weight.filter(|weight| weight.is_number()) {
                Some(weight) => {
                    let rendered = js_number_text(weight.as_f64().unwrap_or(f64::NAN));
                    json!({ "numerator": rendered, "denominator": "1", "decimal": rendered, "value": weight })
                }
                None => Value::Null,
            };
            candidates.push(json!({
                "id": id,
                "eligibility": "true",
                "supportLevel": support_level,
                "rawValue": raw_value,
                "rank": null,
                "trace": [],
                "provenance": provenance,
                "unresolved": [],
            }));
        }
        let summary_candidates = array(&summary, "candidates");
        let probability = |candidate: &Value, key: &str| number(candidate, key).unwrap_or(f64::NAN);
        let id_of = |candidate: &Value| text(candidate, "id").unwrap_or("").to_string();
        let mut descending: Vec<&Value> = summary_candidates.iter().collect();
        descending.sort_by(|left, right| {
            by_difference_then_id(probability(right, "nextSelectionProbability") - probability(left, "nextSelectionProbability"), &id_of(left), &id_of(right))
        });
        let mut ascending: Vec<&Value> = summary_candidates.iter().collect();
        ascending.sort_by(|left, right| {
            by_difference_then_id(probability(left, "nextSelectionProbability") - probability(right, "nextSelectionProbability"), &id_of(left), &id_of(right))
        });
        let ids = |items: &[&Value]| Value::Array(items.iter().take(3).map(|item| item.get("id").cloned().unwrap_or(Value::Null)).collect());
        let impossible: Vec<Value> = summary_candidates
            .iter()
            .filter(|candidate| number(candidate, "everSelectedProbability") == Some(0.0))
            .map(|candidate| candidate.get("id").cloned().unwrap_or(Value::Null))
            .collect();
        let mut sequence_scenario = Map::new();
        sequence_scenario.insert("id".into(), scenario.get("id").cloned().unwrap_or(Value::Null));
        if let Some(label) = field(&scenario, "label") {
            sequence_scenario.insert("label".into(), label.clone());
        }
        if let Some(prevalence) = field(&scenario, "prevalence") {
            sequence_scenario.insert("prevalence".into(), prevalence.clone());
        }
        sequence_scenario.insert("poolComplete".into(), Value::Bool(true));
        sequence_scenario.insert("supportLevel".into(), Value::from(support_level));
        sequence_scenario.insert("candidates".into(), Value::Array(candidates));
        sequence_scenario.insert("horizonDays".into(), request.get("horizonDays").cloned().unwrap_or(Value::Null));
        sequence_scenario.insert(
            "summary".into(),
            json!({
                "topOutcomes": ids(&descending),
                "bottomEligibleOutcomes": ids(&ascending),
                "impossibleOutcomes": impossible,
                "unresolvedOutcomes": [],
                "dominantFactors": [],
            }),
        );
        sequence_scenario.insert("unresolved".into(), Value::Array(unresolved.clone()));
        let mut build = BuildExtra::of_request(request);
        build.sequence = Some(summary);
        build.unresolved = Some(unresolved);
        let result = self.build_result("sequence", &metadata, &surface, vec![Value::Object(sequence_scenario)], build);
        self.store_result(result, &outputs_of(request, &["json", "sequence"]), false)
    }

    pub fn compare(&self, request: &Value) -> ToolResult<Value> {
        let before_source = field(request, "before");
        let after_source = field(request, "after");
        let before_manifest = field(request, "beforeManifest");
        let after_manifest = field(request, "afterManifest");
        let manifest_mode = before_manifest.is_some() || after_manifest.is_some();
        if manifest_mode != (before_source.is_none() && after_source.is_none()) {
            return Err(refuse("PROBABILITY_COMPARE_INPUT_AMBIGUOUS", "Compare either before/after sources or beforeManifest/afterManifest"));
        }
        if manifest_mode && (before_manifest.is_none() || after_manifest.is_none()) {
            return Err(refuse("PROBABILITY_COMPARE_MANIFEST_REQUIRED", "Custom-pool comparison requires both beforeManifest and afterManifest"));
        }
        if !manifest_mode && (before_source.is_none() || after_source.is_none()) {
            return Err(refuse("PROBABILITY_COMPARE_SOURCE_REQUIRED", "Source comparison requires both before and after"));
        }
        // `{ ...request, customPoolManifest }` or `{ ...request, source }`.
        let side_request = |manifest: Option<&Value>, source: Option<&Value>| -> Value {
            let mut side = json_object(request);
            if let Some(manifest) = manifest {
                side.remove("source");
                side.insert("customPoolManifest".into(), manifest.clone());
            }
            if let Some(source) = source {
                side.remove("customPoolManifest");
                side.insert("source".into(), source.clone());
            }
            Value::Object(side)
        };
        let before = if manifest_mode {
            self.analyze_unstored("evaluate", &side_request(before_manifest, None), Map::new())?
        } else {
            self.analyze_unstored("evaluate", &side_request(None, before_source), Map::new())?
        };
        let after = if manifest_mode {
            self.analyze_unstored("evaluate", &side_request(after_manifest, None), Map::new())?
        } else {
            self.analyze_unstored("evaluate", &side_request(None, after_source), Map::new())?
        };
        let mut metadata = json_object(after.result.get("metadata").unwrap_or(&Value::Null));
        let compare_key = hash_canonical(&json!({
            "operation": "compare",
            "before": cache_key_of(&before.result),
            "after": cache_key_of(&after.result),
        }));
        metadata.insert("cacheKey".into(), Value::from(compare_key));
        let metadata = Value::Object(metadata);
        if let Some(cached) = cached_by_key(&metadata_cache_key(&metadata)) {
            return Ok(cached);
        }
        let side = |analyzed: &Analyzed| {
            let result_metadata = analyzed.result.get("metadata").unwrap_or(&Value::Null);
            json!({
                "analysisId": analyzed.result.get("analysisId").cloned().unwrap_or(Value::Null),
                "scenarioHash": result_metadata.get("scenarioHash").cloned().unwrap_or(Value::Null),
                "adapterId": result_metadata.get("adapterId").cloned().unwrap_or(Value::Null),
                "adapterVersion": result_metadata.get("adapterVersion").cloned().unwrap_or(Value::Null),
                "scenarios": analyzed.result.get("scenarios").cloned().unwrap_or_else(|| json!([])),
            })
        };
        let mut body = Map::new();
        body.insert("before".into(), side(&before));
        body.insert("after".into(), side(&after));
        if let Some(bands) = field(request, "acceptanceBands") {
            body.insert("acceptanceBands".into(), bands.clone());
        }
        let comparison = call("probability.compare", body)?;
        let mut unresolved = array(&before.result, "unresolved").to_vec();
        unresolved.extend(array(&after.result, "unresolved").iter().cloned());
        let mut build = BuildExtra::of_request(request);
        build.comparison = Some(comparison);
        build.unresolved = Some(unresolved);
        let scenarios = array(&after.result, "scenarios").to_vec();
        let result = self.build_result("compare", &metadata, &after.surface, scenarios, build);
        self.store_result(result, &outputs_of(request, &["json", "comparison"]), false)
    }

    pub fn render(&self, request: &Value) -> ToolResult<Value> {
        let analysis_id = text(request, "analysisId").unwrap_or("");
        let result = match cached_by_id(analysis_id) {
            Some(result) => result,
            None => self.retained_analysis(request)?,
        };
        let metadata = result.get("metadata").cloned().unwrap_or(Value::Null);
        if text(&metadata, "workspaceId") != Some(self.workspace_id()) {
            return Err(refuse("PROBABILITY_ANALYSIS_WORKSPACE_MISMATCH", "Analysis belongs to a different workspace"));
        }
        // A stale result: the same analysis with a warning, operation render.
        let stale = |result: &Value, diagnostic: Value| -> Value {
            let mut stale = json_object(result);
            stale.insert("status".into(), Value::from("stale"));
            stale.insert("operation".into(), Value::from("render"));
            let mut diagnostics = array(result, "diagnostics").to_vec();
            diagnostics.push(diagnostic);
            stale.insert("diagnostics".into(), Value::Array(diagnostics));
            Value::Object(stale)
        };
        if let Some(expected) = text(request, "expectedScenarioHash") {
            if Some(expected) != text(&metadata, "scenarioHash") {
                let diagnostic = json!({
                    "code": "PROBABILITY_SCENARIO_STALE",
                    "severity": "warning",
                    "category": "validation",
                    "message": "The expected scenario hash does not match this cached analysis; run analysis for the current scenario set before rendering",
                    "details": {
                        "expectedScenarioHash": expected,
                        "analysisScenarioHash": metadata.get("scenarioHash").cloned().unwrap_or(Value::Null),
                    },
                });
                return self.store_result(stale(&result, diagnostic), &["json".to_string()], false);
            }
        }
        let adapter_id = result.get("adapter").and_then(|adapter| adapter.get("id")).and_then(Value::as_str).unwrap_or("");
        self.verify_game_version(adapter_id);
        let snapshot = match text(&metadata, "sourceScope") {
            None | Some("none") => None,
            Some(scope) => {
                let paths = strings(array(&metadata, "sourcePaths"));
                Some(self.scan(&paths, if scope == "shared" { EmptyScope::Shared } else { EmptyScope::Domain })?)
            }
        };
        if let Some(snapshot) = &snapshot {
            if Some(snapshot.revision.as_str()) != text(&metadata, "sourceRevision") {
                let diagnostic = json!({
                    "code": "PROBABILITY_ANALYSIS_STALE",
                    "severity": "warning",
                    "category": "validation",
                    "message": "Workspace sources changed after this analysis; run the analysis again before rendering",
                    "details": {
                        "analysisRevision": metadata.get("sourceRevision").cloned().unwrap_or(Value::Null),
                        "currentRevision": snapshot.revision,
                    },
                });
                return self.store_result(stale(&result, diagnostic), &["json".to_string()], false);
            }
        }
        let filter = field(request, "filter");
        let filter_strings = |key: &str| -> BTreeSet<String> { filter.map(|filter| strings(array(filter, key))).unwrap_or_default().into_iter().collect() };
        let normalize = |path: &str| path.replace('\\', "/").to_lowercase();
        let scenario_ids = filter_strings("scenarioIds");
        let candidate_ids = filter_strings("candidateIds");
        let source_paths: BTreeSet<String> = filter_strings("sourcePaths").iter().map(|path| normalize(path)).collect();
        let metrics = filter_strings("metrics");
        let offset = filter.and_then(|filter| number(filter, "offset")).map(|value| value.max(0.0) as usize).unwrap_or(0);
        let limit = filter.and_then(|filter| number(filter, "limit")).map(|value| value.max(0.0) as usize).unwrap_or(10_000);
        let filtered_scenarios: Vec<Value> = array(&result, "scenarios")
            .iter()
            .filter(|scenario| scenario_ids.is_empty() || text(scenario, "id").is_some_and(|id| scenario_ids.contains(id)))
            .map(|scenario| {
                let kept: Vec<&Value> = array(scenario, "candidates")
                    .iter()
                    .filter(|candidate| {
                        (candidate_ids.is_empty() || text(candidate, "id").is_some_and(|id| candidate_ids.contains(id)))
                            && (source_paths.is_empty()
                                || array(candidate, "provenance")
                                    .iter()
                                    .any(|item| text(item, "path").is_some_and(|path| source_paths.contains(&normalize(path)))))
                    })
                    .collect();
                let start = offset.min(kept.len());
                let end = offset.saturating_add(limit).min(kept.len());
                let candidates: Vec<Value> = kept[start..end].iter().map(|candidate| filter_candidate_metrics(candidate, &metrics)).collect();
                let mut scenario = json_object(scenario);
                scenario.insert("candidates".into(), Value::Array(candidates));
                Value::Object(scenario)
            })
            .collect();
        let severities = filter_strings("diagnosticSeverities");
        let diagnostics: Vec<Value> = array(&result, "diagnostics")
            .iter()
            .filter(|diagnostic| severities.is_empty() || text(diagnostic, "severity").is_some_and(|severity| severities.contains(severity)))
            .cloned()
            .collect();
        let mut filtered = json_object(&result);
        filtered.insert("operation".into(), Value::from("render"));
        filtered.insert("scenarios".into(), Value::Array(filtered_scenarios));
        filtered.insert("diagnostics".into(), Value::Array(diagnostics));
        let mut outputs = vec!["json".to_string()];
        outputs.extend(strings(array(request, "outputs")));
        let include_html = field(request, "includeHtml").and_then(Value::as_bool).unwrap_or(false);
        self.store_result(Value::Object(filtered), &outputs, include_html)
    }
}

/// The `prevalenceAggregate` of `buildResult`: prevalence-weighted eligibility and probability per
/// candidate, over the scenarios that declare a prevalence.
fn prevalence_aggregate(scenarios: &[Value]) -> Option<Value> {
    let rows: Vec<(&Value, f64)> = scenarios.iter().filter_map(|scenario| number(scenario, "prevalence").map(|prevalence| (scenario, prevalence))).collect();
    let total = rows.iter().fold(0.0_f64, |sum, (_, prevalence)| sum + prevalence);
    if total <= 0.0 {
        return None;
    }
    let mut ids: Vec<String> = Vec::new();
    for (scenario, _) in &rows {
        for candidate in array(scenario, "candidates") {
            if let Some(id) = text(candidate, "id") {
                if !ids.iter().any(|known| known == id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    ids.sort_by(|left, right| compare_code_units(left, right));
    let candidates: Vec<Value> = ids
        .iter()
        .map(|id| {
            let found: Vec<(f64, &Value)> = rows
                .iter()
                .filter_map(|(scenario, prevalence)| {
                    array(scenario, "candidates").iter().find(|candidate| text(candidate, "id") == Some(id.as_str())).map(|candidate| (*prevalence, candidate))
                })
                .collect();
            let eligibility =
                found.iter().fold(0.0_f64, |sum, (prevalence, candidate)| sum + if text(candidate, "eligibility") == Some("true") { *prevalence } else { 0.0 })
                    / total;
            let probability_rows: Vec<(f64, f64)> = found
                .iter()
                .filter_map(|(prevalence, candidate)| number(candidate, "conditionalProbability").map(|probability| (*prevalence, probability)))
                .collect();
            let mut entry = Map::new();
            entry.insert("id".into(), Value::from(id.clone()));
            entry.insert("eligibilityPrevalence".into(), num(eligibility));
            if probability_rows.len() == found.len() {
                let weighted = probability_rows.iter().fold(0.0_f64, |sum, (prevalence, probability)| sum + prevalence * probability) / total;
                entry.insert("weightedConditionalProbability".into(), num(weighted));
            }
            Value::Object(entry)
        })
        .collect();
    Some(json!({ "prevalenceTotal": num(total), "candidates": candidates }))
}

/// The simulated frequencies and timings of one scenario merged into its analysis, as `simulate` did.
fn merge_simulation(scenario: &Value, scenario_index: usize, summaries: &[Value], request_scenarios: &[Value]) -> Value {
    let summary = summaries.iter().find(|summary| text(summary, "scenarioId") == text(scenario, "id"));
    let sampled_paths: BTreeSet<String> = request_scenarios
        .get(scenario_index)
        .map(|requested| array(requested, "uncertainInputs").iter().filter_map(|input| text(input, "path").map(str::to_string)).collect::<BTreeSet<String>>())
        .unwrap_or_default();
    let after_sampling = |issue: &Value| text(issue, "path").is_none_or(|path| !sampled_paths.contains(path));
    let candidates: Vec<Value> = array(scenario, "candidates")
        .iter()
        .map(|candidate| {
            let sampled = summary.and_then(|summary| array(summary, "candidates").iter().find(|item| text(item, "id") == text(candidate, "id")));
            let remaining: Vec<Value> = array(candidate, "unresolved").iter().filter(|issue| after_sampling(issue)).cloned().collect();
            let mut merged = json_object(candidate);
            merged.insert("unresolved".into(), Value::Array(remaining.clone()));
            let Some(sampled) = sampled else { return Value::Object(merged) };
            let sampled_frequency = field(sampled, "frequency").is_some() || field(sampled, "timingSampleCount").is_some();
            if remaining.is_empty() && sampled_frequency {
                merged.insert("supportLevel".into(), Value::from("sampled"));
            }
            for (from, to) in [
                ("frequency", "sampledFrequency"),
                ("confidenceInterval", "confidenceInterval"),
                ("timingQuantilesDays", "timingQuantilesDays"),
                ("timingQuantileIntervals", "timingQuantileIntervals"),
                ("timingSampleCount", "timingSampleCount"),
                ("timingEvaluations", "timingEvaluations"),
                ("timingReservoirCapacity", "timingReservoirCapacity"),
                ("timingMethod", "timingMethod"),
                ("timingConfidenceMethod", "timingConfidenceMethod"),
            ] {
                if let Some(value) = field(sampled, from) {
                    merged.insert(to.into(), value.clone());
                }
            }
            Value::Object(merged)
        })
        .collect();
    let level = |wanted: &str| candidates.iter().any(|candidate| text(candidate, "supportLevel") == Some(wanted));
    let support_level: Option<Value> = if level("unsupported") {
        Some(Value::from("unsupported"))
    } else if level("external") {
        Some(Value::from("external"))
    } else if level("bounded") {
        Some(Value::from("bounded"))
    } else if level("sampled") {
        Some(Value::from("sampled"))
    } else {
        scenario.get("supportLevel").cloned()
    };
    let mut merged = json_object(scenario);
    if let Some(support_level) = support_level {
        merged.insert("supportLevel".into(), support_level);
    }
    merged.insert("candidates".into(), Value::Array(candidates));
    merged.insert("unresolved".into(), Value::Array(array(scenario, "unresolved").iter().filter(|issue| after_sampling(issue)).cloned().collect()));
    Value::Object(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoi4_core::tool::{ToolRequest, ToolWorkspace};
    use std::path::PathBuf;

    const DECISION: &str = "policy = {\n    transfer = {\n        ai_will_do = { factor = 2 modifier = { factor = 3 has_war = yes } }\n    }\n}\n";

    /// A synthetic workspace under the temp folder: one mod root with the given files.
    fn workspace(label: &str, files: &[(&str, &str)], game_root: Option<&Path>) -> (ToolCtx, PathBuf) {
        let base = std::env::temp_dir().join(format!("hpa{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mod_root = base.join("m");
        let artifacts = base.join("a");
        let cache = base.join("c");
        for directory in [&mod_root, &artifacts, &cache] {
            std::fs::create_dir_all(directory).unwrap();
        }
        for (relative, content) in files {
            let path = mod_root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut workspace = json!({
            "id": format!("ws-{label}"),
            "name": label,
            "modRoot": mod_root.to_string_lossy(),
            "dependencyRoots": [],
            "dlcLayers": [],
            "artifactRoot": artifacts.to_string_lossy(),
            "cacheRoot": cache.to_string_lossy(),
            "writeEnabled": true,
            "workspaceIdentity": hash_canonical(&json!(format!("identity-{label}"))),
            "ownerIdentity": hash_canonical(&json!("owner")),
            "roots": [{ "kind": "mod", "path": mod_root.to_string_lossy(), "loadOrder": 0, "replacePaths": [], "writable": true }],
            "registration": { "roots": { "focus": ["common/national_focus"] } },
        });
        if let Some(game_root) = game_root {
            workspace["gameRoot"] = json!(game_root.to_string_lossy());
        }
        let workspace: ToolWorkspace = serde_json::from_value(workspace).unwrap();
        let ctx = ToolCtx::from_request(&ToolRequest { arguments: json!({}), workspace: Some(workspace) }).unwrap();
        (ctx, base)
    }

    fn scenario_set(id: &str) -> Value {
        json!({ "schemaVersion": "1.0", "id": id, "scenarios": [{ "id": "war", "actor": "GER", "state": { "has_war": true } }] })
    }

    fn decision_request(extra: Value) -> Value {
        let mut request = json!({
            "adapter": "decision_ai_will_do",
            "source": { "identifier": "transfer" },
            "candidatePool": ["transfer"],
            "scenarioSet": scenario_set("decision"),
        });
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    }

    #[test]
    fn inspect_without_input_lists_the_adapters() {
        let (ctx, base) = workspace("inspect-none", &[], None);
        let answer = Analyzer::new(&ctx).inspect(&json!({})).unwrap();
        assert!(answer["adapters"].as_array().unwrap().len() > 5);
        assert_eq!(answer["artifacts"], json!([]));
        assert_eq!(answer["filesScanned"], json!([]));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn inspect_finds_the_decision_and_stores_the_report() {
        let (ctx, base) = workspace("inspect-src", &[("common/decisions/x.txt", DECISION)], None);
        let analyzer = Analyzer::new(&ctx);
        let answer =
            analyzer.inspect(&json!({ "adapter": "decision_ai_will_do", "source": { "identifier": "transfer" }, "candidatePool": ["transfer"] })).unwrap();
        assert_eq!(answer["surface"]["adapter"]["id"], "decision_ai_will_do");
        assert_eq!(answer["surface"]["candidateCount"], 1);
        assert_eq!(answer["surface"]["candidates"][0]["id"], "transfer");
        assert_eq!(answer["surface"]["gameVersionVerification"]["status"], "adapter_target_only");
        assert_eq!(answer["artifacts"].as_array().unwrap().len(), 1);
        assert!(answer["artifacts"][0]["name"].as_str().unwrap().starts_with("probability-inspect-"));
        // Without an adapter the inventory names what is there.
        let discovery = analyzer.inspect(&json!({ "source": { "identifier": "transfer" } })).unwrap();
        assert_eq!(discovery["discovery"]["reason"], "source_inventory");
        assert_eq!(discovery["discovery"]["suggestedAdapter"], "decision_ai_will_do");
        // An adapter with nothing to weigh falls back to the inventory.
        let empty = analyzer.inspect(&json!({ "adapter": "technology_ai_will_do", "source": { "identifier": "transfer" } })).unwrap();
        assert!(empty["discovery"]["reason"].is_string());
        assert!(empty.get("surface").is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn inputs_are_refused_with_the_service_error_codes() {
        let (ctx, base) = workspace("refusals", &[("common/decisions/x.txt", DECISION)], None);
        let analyzer = Analyzer::new(&ctx);
        let manifest = json!({ "schemaVersion": "1.0", "id": "pool", "selection": { "mode": "categorical_weighted", "cadence": "daily" }, "candidates": [{ "id": "a", "weight": 1 }], "transitions": [] });
        let code = |result: ToolResult<Value>| result.unwrap_err().code;
        assert_eq!(code(analyzer.inspect(&json!({ "source": {}, "customPoolManifest": manifest }))), "PROBABILITY_INPUT_AMBIGUOUS");
        assert_eq!(code(analyzer.inspect(&json!({ "adapter": "decision_ai_will_do", "customPoolManifest": manifest }))), "PROBABILITY_ADAPTER_MISMATCH");
        assert_eq!(code(analyzer.evaluate(&json!({ "scenarioSet": scenario_set("none") }))), "PROBABILITY_INPUT_AMBIGUOUS");
        assert_eq!(
            code(analyzer.evaluate(&json!({ "adapter": "decision_ai_will_do", "customPoolManifest": manifest, "scenarioSet": scenario_set("mismatch") }))),
            "PROBABILITY_ADAPTER_MISMATCH"
        );
        let mut foreign = scenario_set("foreign");
        foreign["workspaceId"] = json!("another-workspace");
        assert_eq!(code(analyzer.evaluate(&decision_request(json!({ "scenarioSet": foreign })))), "PROBABILITY_SCENARIO_WORKSPACE_MISMATCH");
        assert_eq!(code(analyzer.compare(&json!({ "scenarioSet": scenario_set("c") }))), "PROBABILITY_COMPARE_INPUT_AMBIGUOUS");
        assert_eq!(code(analyzer.compare(&json!({ "beforeManifest": manifest, "scenarioSet": scenario_set("c") }))), "PROBABILITY_COMPARE_MANIFEST_REQUIRED");
        assert_eq!(
            code(analyzer.compare(&json!({ "before": { "identifier": "transfer" }, "scenarioSet": scenario_set("c") }))),
            "PROBABILITY_COMPARE_SOURCE_REQUIRED"
        );
        assert_eq!(
            code(analyzer.render(&json!({ "analysisId": "probability-unknown", "outputs": [], "includeHtml": false }))),
            "PROBABILITY_ANALYSIS_NOT_CACHED"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn evaluate_stores_the_result_and_render_restores_it() {
        let (ctx, base) = workspace("evaluate", &[("common/decisions/x.txt", DECISION)], None);
        let analyzer = Analyzer::new(&ctx);
        let request = decision_request(json!({ "outputs": ["json"] }));
        let result = analyzer.evaluate(&request).unwrap();
        assert_eq!(result["schemaVersion"], "1.0");
        assert_eq!(result["operation"], "evaluate");
        assert!(["complete", "partial"].contains(&result["status"].as_str().unwrap()));
        let analysis_id = result["analysisId"].as_str().unwrap().to_string();
        assert!(analysis_id.starts_with("probability-"));
        assert_eq!(analysis_id.len(), "probability-".len() + 24);
        assert_eq!(result["metadata"]["sourceScope"], "domain");
        assert_eq!(result["metadata"]["adapterId"], "decision_ai_will_do");
        assert_eq!(result["metadata"]["cacheKey"].as_str().unwrap().len(), 64);
        assert_eq!(result["scenarios"].as_array().unwrap().len(), 1);
        assert_eq!(result["scenarios"][0]["candidates"][0]["id"], "transfer");
        let resources = result["resources"].as_array().unwrap();
        assert!(resources.iter().any(|resource| resource["name"] == format!("{analysis_id}.json")));
        // The same request answers the retained result.
        let again = analyzer.evaluate(&request).unwrap();
        assert_eq!(again, result);
        // Render filters the retained result and writes it again.
        let rendered = analyzer.render(&json!({ "analysisId": analysis_id, "outputs": [], "includeHtml": false, "filter": { "candidateIds": ["transfer"], "offset": 0, "limit": 10 } })).unwrap();
        assert_eq!(rendered["operation"], "render");
        assert_eq!(rendered["analysisId"], analysis_id);
        assert_eq!(rendered["scenarios"][0]["candidates"].as_array().unwrap().len(), 1);
        let none = analyzer
            .render(
                &json!({ "analysisId": analysis_id, "outputs": [], "includeHtml": false, "filter": { "candidateIds": ["other"], "offset": 0, "limit": 10 } }),
            )
            .unwrap();
        assert_eq!(none["scenarios"][0]["candidates"], json!([]));
        // A stale scenario hash is reported, not rendered.
        let stale =
            analyzer.render(&json!({ "analysisId": analysis_id, "expectedScenarioHash": "0".repeat(64), "outputs": [], "includeHtml": false })).unwrap();
        assert_eq!(stale["status"], "stale");
        assert!(stale["diagnostics"].as_array().unwrap().iter().any(|diagnostic| diagnostic["code"] == "PROBABILITY_SCENARIO_STALE"));
        // Without the in-memory cache the stored JSON restores the analysis.
        clear_caches();
        let restored = analyzer.render(&json!({ "analysisId": analysis_id, "outputs": [], "includeHtml": false })).unwrap();
        assert_eq!(restored["operation"], "render");
        assert_eq!(restored["metadata"]["cacheKey"], result["metadata"]["cacheKey"]);
        // A changed source makes the analysis stale.
        std::fs::write(Path::new(&ctx.workspace.mod_root).join("common/decisions/x.txt"), format!("{DECISION}# changed\n")).unwrap();
        let changed = analyzer.render(&json!({ "analysisId": analysis_id, "outputs": [], "includeHtml": false })).unwrap();
        assert_eq!(changed["status"], "stale");
        assert!(changed["diagnostics"].as_array().unwrap().iter().any(|diagnostic| diagnostic["code"] == "PROBABILITY_ANALYSIS_STALE"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn sweep_and_simulate_add_their_summaries() {
        let (ctx, base) = workspace("sweep-sim", &[], None);
        let analyzer = Analyzer::new(&ctx);
        let inline = "country_event = { id = sweep.1 option = { name = sweep.1.a ai_chance = { base = variable.pressure } } option = { name = sweep.1.b ai_chance = { base = 100 } } }";
        let request = |extra: Value, input: Value| {
            let mut request = json!({
                "adapter": "event_option_ai_chance",
                "source": { "inlineClausewitz": inline },
                "scenarioSet": { "schemaVersion": "1.0", "id": "range-set", "scenarios": [{ "id": "range", "state": {}, "uncertainInputs": [input] }] },
            });
            for (key, value) in extra.as_object().unwrap() {
                request[key] = value.clone();
            }
            request
        };
        let swept = analyzer
            .sweep(&request(
                json!({ "sweep": { "paths": ["variable.pressure"], "steps": 3, "pairwise": false, "findRankReversals": true } }),
                json!({ "path": "variable.pressure", "range": { "min": 0, "max": 10 } }),
            ))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(swept["operation"], "sweep");
        assert_eq!(swept["metadata"]["sourceScope"], "shared");
        assert!(!swept["sweep"]["points"].as_array().unwrap().is_empty());
        let simulated = analyzer
            .simulate(&request(
                json!({ "samples": 50, "seed": 3, "confidenceLevel": 0.95, "samplingMethod": "latin_hypercube" }),
                json!({ "path": "variable.pressure", "distribution": { "kind": "uniform", "min": 0, "max": 10 } }),
            ))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(simulated["operation"], "simulate");
        assert_eq!(simulated["metadata"]["seed"], 3);
        assert_eq!(simulated["metadata"]["samples"], 50);
        assert_eq!(simulated["simulation"][0]["scenarioId"], "range");
        assert_eq!(simulated["simulation"][0]["samples"], 50);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn custom_pools_evaluate_sequence_and_compare() {
        let (ctx, base) = workspace("custom", &[], None);
        let analyzer = Analyzer::new(&ctx);
        let manifest = json!({
            "schemaVersion": "1.0", "id": "pool",
            "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "candidates": [{ "id": "once", "weight": 1, "oneTime": true }, { "id": "repeat", "weight": 1 }],
            "transitions": [{ "when": "selected.one_time == true", "actions": [{ "operation": "remove", "target": "selected.candidate", "value": null }] }],
        });
        let evaluated = analyzer.evaluate(&json!({ "customPoolManifest": manifest, "scenarioSet": { "schemaVersion": "1.0", "id": "set", "scenarios": [{ "id": "baseline", "state": {} }] } })).unwrap();
        assert_eq!(evaluated["metadata"]["adapterId"], "custom_weighted_pool");
        assert_eq!(evaluated["metadata"]["gameVersionVerification"]["status"], "adapter_target_only");
        assert_eq!(evaluated["scenarios"][0]["candidates"].as_array().unwrap().len(), 2);
        let sequenced = analyzer
            .sequence(&json!({
                "scenarioSet": { "schemaVersion": "1.0", "id": "sequence", "scenarios": [{ "id": "baseline", "state": {} }] },
                "customPoolManifest": manifest, "horizonDays": 3, "maxSteps": 3, "samples": 1000, "seed": 7, "confidenceLevel": 0.95, "outputs": ["json"],
            }))
            .unwrap();
        assert_eq!(sequenced["operation"], "sequence");
        assert_eq!(sequenced["sequence"]["method"], "exact_state_distribution");
        let once = sequenced["sequence"]["candidates"].as_array().unwrap().iter().find(|candidate| candidate["id"] == "once").unwrap();
        assert!((once["expectedSelections"].as_f64().unwrap() - 0.875).abs() < 1e-12);
        assert_eq!(sequenced["scenarios"][0]["summary"]["topOutcomes"].as_array().unwrap().len(), 2);
        assert_eq!(sequenced["scenarios"][0]["candidates"][0]["rawValue"]["decimal"], "1");
        let mut heavier = manifest.clone();
        heavier["candidates"][1]["weight"] = json!(3);
        let compared = analyzer
            .compare(&json!({ "beforeManifest": manifest, "afterManifest": heavier, "scenarioSet": { "schemaVersion": "1.0", "id": "set", "scenarios": [{ "id": "baseline", "state": {} }] } }))
            .unwrap();
        assert_eq!(compared["operation"], "compare");
        assert!(compared["comparison"].is_object());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_game_version_is_read_from_the_launcher_settings() {
        let base = std::env::temp_dir().join(format!("hpa{}-game", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (ctx, work) = workspace("game", &[], Some(base.as_path()));
        let analyzer = Analyzer::new(&ctx);
        let verify = || analyzer.verify_game_version("decision_ai_will_do");
        let missing = verify();
        assert_eq!(missing["status"], "version_unknown");
        assert!(missing["reason"].as_str().unwrap().contains("launcher-settings.json"));
        let write = |content: &str| std::fs::write(base.join("launcher-settings.json"), content).unwrap();
        write("7");
        assert_eq!(verify()["reason"], "launcher-settings.json does not contain a version object");
        write("{\"version\":\"Operation Postern v1.19.5 (c184)\"}");
        assert_eq!(verify()["reason"], "launcher-settings.json is missing version or rawVersion");
        write("{\"version\":\"Operation Postern v1.19.5 (C184)  \",\"rawVersion\":\"1.19.5.0\"}");
        let verified = verify();
        assert_eq!(verified["status"], "workspace_verified");
        assert_eq!(verified["observedChecksum"], "c184");
        write("{\"version\":\"Next v1.20 (ffff)\",\"rawVersion\":\"1.20.0.0\"}");
        let observed = verify();
        assert_eq!(observed["status"], "workspace_observed");
        assert_eq!(observed["observedRawVersion"], "1.20.0.0");
        assert_eq!(analyzer.verify_game_version("custom_weighted_pool")["status"], "adapter_target_only");
        let _ = std::fs::remove_dir_all(base);
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn the_analysis_cache_keeps_the_newest_entries() {
        let entry =
            |index: usize| json!({ "analysisId": format!("probability-cache-test-{index}"), "metadata": { "cacheKey": format!("cache-test-key-{index}") } });
        for index in 0..(ANALYSIS_CACHE_ENTRIES + 4) {
            remember_analysis(&entry(index));
        }
        let held = state();
        assert!(held.by_id.len() <= ANALYSIS_CACHE_ENTRIES);
    }

    #[test]
    fn checksums_and_numbers_follow_javascript() {
        assert_eq!(observed_checksum("Operation Postern v1.19.5 (c184)").as_deref(), Some("c184"));
        assert_eq!(observed_checksum("v (AbC1) \t").as_deref(), Some("abc1"));
        assert_eq!(observed_checksum("v (a b)"), None);
        assert_eq!(observed_checksum("v ()"), None);
        assert_eq!(num(3.0), json!(3));
        assert_eq!(num(0.5), json!(0.5));
        assert_eq!(num(f64::NAN), Value::Null);
        let mut value = json!({ "a": [1.0, 2.5], "b": { "c": -0.0 } });
        normalize_numbers(&mut value);
        assert_eq!(value["a"][0].as_i64(), Some(1));
        assert_eq!(value["b"]["c"].as_i64(), Some(0));
        assert_eq!(value["a"][1].as_f64(), Some(2.5));
        assert_eq!(by_difference_then_id(f64::NAN, "a", "b"), Ordering::Less);
        assert_eq!(by_difference_then_id(-1.0, "b", "a"), Ordering::Less);
    }
}
