//! `tool.scenario_test`: a versioned suite run in bounded pages through fixed read-only operations,
//! with a signed continuation that pins every selection input.
//!
//! Ported from `src/hoi4_agent_tools/scenario-suite/service.ts` (`ScenarioAnalyzer.test`,
//! `issueToken`, `readToken`, `caseAssertions`), commit `ef3d2215`. The continuation is signed
//! with the server's journal key exactly as `ServerState.authenticateJournal` does: HMAC-SHA256
//! of the canonical JSON of the payload, as lower-case hex, with the key read from the
//! `journal-hmac.key` file of the request's top-level `serverStateRoot`. The key is never sent in
//! a request or an answer.
//!
//! The `tool` domain calls the other domains' `tool.*` operations through `OpContext::call`. An
//! operation that is not registered answers `None`, which is reported as the TypeScript
//! `ENGINE_UNAVAILABLE` refusal.

use std::collections::BTreeMap;
use std::path::PathBuf;

use hoi4_core::canonical::{canonical_json, hash_canonical, sha256_hex};
use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::{ToolWorkspace, tool_op_name};
use hoi4_engine::symbol_index::SymbolKind;
use hoi4_engine::workspace_paths::{Access, PathError, resolve};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::artifact::{Report, analysis_source_evidence, publish_report};
use crate::impact::tool_version;
use crate::mechanic::run_mechanic_case;
use crate::model::validate_suite;
use crate::package::{check_in, path_roots};
use crate::snapshot::Snapshot;
use crate::wire::{Outcome, ServiceError, ServiceResult, answer, read_call};

const MAX_SUITE_BYTES: u64 = 8 * 1024 * 1024;
const KEY_FILE: &str = "journal-hmac.key";
const KEY_BYTES: usize = 32;

fn default_max_cases() -> u64 {
    32
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Arguments {
    #[serde(default)]
    suite: Option<Value>,
    #[serde(default)]
    suite_path: Option<String>,
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default = "default_max_cases")]
    max_cases: u64,
    #[serde(default)]
    expected_revision: Option<String>,
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0_u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The server's journal authentication, with its key read from `<serverStateRoot>/journal-hmac.key`.
pub struct Journal {
    key: Vec<u8>,
}

impl Journal {
    #[cfg(test)]
    pub fn new(key: Vec<u8>) -> Self {
        Journal { key }
    }

    /// `ServerState.serverState()`: `None` when the request names no state root or its key file is
    /// absent or not 32 bytes.
    pub fn from_request(request: &Value) -> Option<Journal> {
        let root = request.get("serverStateRoot")?.as_str()?;
        let key = std::fs::read(PathBuf::from(root).join(KEY_FILE)).ok()?;
        (key.len() == KEY_BYTES).then_some(Journal { key })
    }

    /// `authenticateJournal`.
    pub fn authenticate(&self, payload: &Value) -> String {
        hex(&hmac_sha256(&self.key, canonical_json(payload).as_bytes()))
    }

    /// `verifyJournal`, in constant time.
    pub fn verify(&self, payload: &Value, tag: &str) -> bool {
        if !is_hex64(tag) {
            return false;
        }
        let expected = self.authenticate(payload);
        let mut difference = 0_u8;
        for (left, right) in expected.bytes().zip(tag.bytes()) {
            difference |= left ^ right;
        }
        difference == 0
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `Buffer.toString('base64url')`: no padding.
pub fn base64url_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for position in 0..=chunk.len() {
            output.push(ALPHABET[((value >> (18 - 6 * position)) & 63) as usize] as char);
        }
    }
    output
}

/// `Buffer.from(text, 'base64url')`: both alphabets, characters outside them are skipped, and
/// decoding stops at padding.
pub fn base64url_decode(text: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    let (mut accumulator, mut bits) = (0_u32, 0_u32);
    for character in text.bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    output
}

/// `issueToken`.
pub fn issue_token(journal: &Journal, payload: &Value) -> String {
    format!("{}.{}", base64url_encode(canonical_json(payload).as_bytes()), journal.authenticate(payload))
}

/// `continuationSchema` (strict): the checked payload.
fn continuation_payload(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    const KEYS: [&str; 9] = ["version", "workspaceIdentity", "principal", "suiteHash", "sourceRevision", "nextIndex", "completedHash", "failed", "unresolved"];
    if map.len() != KEYS.len() || !KEYS.iter().all(|key| map.contains_key(*key)) {
        return None;
    }
    let count = |key: &str| map[key].as_f64().is_some_and(|number| number >= 0.0 && number.fract() == 0.0);
    let hash = |key: &str| map[key].as_str().is_some_and(is_hex64);
    (map["version"].as_f64() == Some(1.0)
        && hash("workspaceIdentity")
        && map["principal"].is_string()
        && hash("suiteHash")
        && hash("sourceRevision")
        && count("nextIndex")
        && hash("completedHash")
        && count("failed")
        && count("unresolved"))
    .then(|| value.clone())
}

/// `readToken`.
pub fn read_token(journal: Option<&Journal>, token: &str) -> Outcome<Value> {
    let Some(journal) = journal else {
        return Err(ServiceError::new("SCENARIO_CONTINUATION_UNAVAILABLE", "Persistent server state is required for suite continuation"));
    };
    let malformed = || ServiceError::new("SCENARIO_CONTINUATION_INVALID", "Malformed continuation");
    let mut parts = token.split('.');
    let (Some(encoded), Some(tag), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(malformed());
    };
    let decoded = String::from_utf8_lossy(&base64url_decode(encoded)).into_owned();
    let payload = serde_json::from_str::<Value>(&decoded).ok().and_then(|value| continuation_payload(&value)).ok_or_else(malformed)?;
    if !journal.verify(&payload, tag) {
        return Err(ServiceError::new("SCENARIO_CONTINUATION_INVALID", "Continuation authentication failed"));
    }
    Ok(payload)
}

/// `atPath`.
fn at_path<'a>(object: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cursor = object;
    for key in path {
        cursor = match cursor {
            Value::Object(map) => map.get(*key)?,
            Value::Array(items) => {
                let index: usize = key.parse().ok().filter(|index: &usize| index.to_string() == *key)?;
                items.get(index)?
            }
            _ => return None,
        };
    }
    Some(cursor)
}

/// `caseAssertions`.
fn case_assertions(assertions: &[Value], output: &Value) -> Vec<Value> {
    assertions
        .iter()
        .map(|assertion| {
            let path: Vec<&str> = assertion["path"].as_array().map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let observed = at_path(output, &path);
            let status = match observed {
                None => "unresolved",
                Some(found) if found == &assertion["expected"] => "passed",
                Some(_) => "failed",
            };
            let mut entry = Map::new();
            entry.insert("id".into(), assertion["id"].clone());
            entry.insert("status".into(), json!(status));
            if let Some(found) = observed {
                entry.insert("observed".into(), found.clone());
            }
            Value::Object(entry)
        })
        .collect()
}

/// The defaults `scenarioSuiteSchema` applies to a parsed suite, which `suiteHash` covers.
fn apply_defaults(suite: &mut Value) {
    fn defaults_for_manifest(manifest: &mut Value) {
        if let Some(map) = manifest.as_object_mut() {
            for key in ["definitions", "calls", "registrations", "localisation", "assets", "requiredCases"] {
                map.entry(key).or_insert_with(|| json!([]));
            }
        }
    }
    fn defaults_for_assertion(assertion: &mut Value) {
        let Some(map) = assertion.as_object_mut() else { return };
        let path_default = |value: &mut Value| {
            if let Some(path) = value.as_object_mut() {
                path.entry("scope").or_insert_with(|| json!("ROOT"));
            }
        };
        match map.get("kind").and_then(Value::as_str) {
            Some("equals" | "end_state") => {
                if let Some(path) = map.get_mut("path") {
                    path_default(path);
                }
            }
            Some("conservation") => {
                map.entry("tolerance").or_insert_with(|| json!(0));
                if let Some(Value::Array(paths)) = map.get_mut("paths") {
                    paths.iter_mut().for_each(path_default);
                }
            }
            Some("array_alignment") => {
                if let Some(Value::Array(paths)) = map.get_mut("paths") {
                    paths.iter_mut().for_each(path_default);
                }
            }
            Some("affordability" | "single_payment") => {
                if let Some(path) = map.get_mut("balance") {
                    path_default(path);
                }
            }
            Some("exclusive_flags") => {
                map.entry("scope").or_insert_with(|| json!("ROOT"));
            }
            Some("cleanup") => {
                map.entry("scope").or_insert_with(|| json!("ROOT"));
                map.entry("flags").or_insert_with(|| json!([]));
                map.entry("targets").or_insert_with(|| json!([]));
            }
            _ => {}
        }
    }
    let Some(cases) = suite.get_mut("cases").and_then(Value::as_array_mut) else { return };
    for case in cases {
        let Some(map) = case.as_object_mut() else { continue };
        map.entry("sourceSelectors").or_insert_with(|| json!([]));
        map.entry("assertions").or_insert_with(|| json!([]));
        map.entry("views").or_insert_with(|| json!(["summary"]));
        if let Some(manifest) = map.get_mut("manifest") {
            defaults_for_manifest(manifest);
        }
        if let Some(test) = map.get_mut("test").and_then(Value::as_object_mut) {
            if let Some(Value::Array(steps)) = test.get_mut("steps") {
                for step in steps {
                    if step.get("kind").and_then(Value::as_str) == Some("effect")
                        && let Some(step) = step.as_object_mut()
                    {
                        step.entry("repeat").or_insert_with(|| json!(1));
                    }
                }
            }
            if let Some(Value::Array(assertions)) = test.get_mut("assertions") {
                assertions.iter_mut().for_each(defaults_for_assertion);
            }
        }
    }
}

fn read_suite_file(workspace: &ToolWorkspace, relative: &str) -> Outcome<(Value, String)> {
    let roots = path_roots(workspace);
    let kinds = vec!["mod".to_string()];
    let reserved = vec![PathBuf::from(&workspace.artifact_root), PathBuf::from(&workspace.cache_root)];
    let resolved = match resolve(&roots, Some(&kinds), &reserved, relative, Access::Read) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return Err(ServiceError::new("PATH_NOT_FOUND_IN_ROOTS", "The path is not inside a configured root")),
        Err(PathError::Refused(refusal)) => return Err(ServiceError::new(refusal.code, refusal.message)),
        Err(PathError::Io(error)) => return Err(ServiceError::new("invalid_request", error.to_string())),
    };
    let metadata = std::fs::metadata(&resolved.path).map_err(|error| ServiceError::new("invalid_request", error.to_string()))?;
    if !metadata.is_file() || metadata.len() > MAX_SUITE_BYTES {
        return Err(ServiceError::new("SCENARIO_SUITE_LIMIT", "Suite file exceeds the bounded reader"));
    }
    let bytes = std::fs::read(&resolved.path).map_err(|error| ServiceError::new("invalid_request", error.to_string()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let parsed: Value = serde_json::from_str(text).map_err(|error| invalid_suite_file(relative, "(file)", &error.to_string()))?;
    Ok((parsed, sha256_hex(&bytes)))
}

/// The refusal of a mistake in a suite file (`parseSuiteFile`): it names the field. The wording of
/// `problem` is this crate's, not the one of `zod` or of `JSON.parse`.
fn invalid_suite_file(suite_path: &str, field: &str, problem: &str) -> ServiceError {
    let message = format!(
        "The suite file {suite_path} is not valid: {field}: {problem}. Correct the file, then run it again; docs/mechanics.md describes the suite format."
    );
    let mut error = ServiceError::new("INVALID_ARGUMENTS", message.chars().take(1_500).collect::<String>());
    error.details.insert("tool".into(), json!("hoi4.scenario_test"));
    error.details.insert("suitePath".into(), json!(suite_path));
    error.details.insert("issues".into(), json!([{ "field": field, "problem": problem }]));
    error
}

/// A failure raised while a case ran: the TypeScript `ServiceError` code, or an `Error` message.
fn failure_reason(error: &ServiceError) -> String {
    let coded = !error.code.is_empty() && error.code.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    if coded { error.code.clone() } else { error.message.clone() }
}

fn error_code_of(value: &Value) -> String {
    value.get("code").and_then(Value::as_str).unwrap_or("INTERNAL_ERROR").to_string()
}

struct Executed {
    output: Value,
    status: &'static str,
    reason: Option<String>,
}

fn execute_case(context: &OpContext, workspace: &ToolWorkspace, snapshot: &Snapshot, item: &Value) -> Executed {
    let selectors = item["sourceSelectors"].as_array().cloned().unwrap_or_default();
    let missing: Vec<Value> = selectors
        .into_iter()
        .filter(|selector| {
            let kind = selector["kind"].as_str().and_then(SymbolKind::parse);
            let id = selector["id"].as_str().unwrap_or("");
            kind.is_none_or(|kind| snapshot.index.find(kind, id).is_none())
        })
        .collect();
    if !missing.is_empty() {
        return Executed {
            output: json!({ "missing": missing }),
            status: if snapshot.complete { "failed" } else { "unresolved" },
            reason: Some("Declared source selector is absent from the active source index".into()),
        };
    }
    let unresolved = |error: &ServiceError| Executed { output: json!({}), status: "unresolved", reason: Some(failure_reason(error)) };
    match item["domain"].as_str() {
        Some("mechanic") => match run_mechanic_case(snapshot, &item["test"]) {
            Ok(report) => {
                let status = match report.get("status").and_then(Value::as_str) {
                    Some("passed") => "completed",
                    Some("failed") => "failed",
                    _ => "unresolved",
                };
                Executed { output: Value::Object(report), status, reason: None }
            }
            Err(error) => unresolved(&error),
        },
        Some("package") => match check_in(workspace, snapshot, &item["manifest"], Some(&snapshot.revision)) {
            Ok(checked) => {
                let complete = checked.data["complete"].as_bool().unwrap_or(false);
                Executed { output: checked.to_value(), status: if complete { "completed" } else { "failed" }, reason: None }
            }
            Err(error) => unresolved(&error),
        },
        _ => {
            let tool = item["tool"].as_str().unwrap_or("");
            let mut arguments = item["arguments"].as_object().cloned().unwrap_or_default();
            arguments.insert("workspaceId".into(), json!(workspace.id));
            let request = json!({ "arguments": arguments, "workspace": workspace });
            match context.call(&tool_op_name(tool), &request, &[]) {
                None => unresolved(&ServiceError::new("ENGINE_UNAVAILABLE", "The operation is not available in this engine")),
                Some(OpResponse { result: Err(error), .. }) => Executed { output: json!({}), status: "unresolved", reason: Some(error_code_of(&error)) },
                Some(OpResponse { result: Ok(output), .. }) => {
                    let failed = matches!(output.get("status").and_then(Value::as_str), Some("error" | "blocked"))
                        || output.pointer("/validation/passed") == Some(&json!(false));
                    Executed { output, status: if failed { "failed" } else { "completed" }, reason: None }
                }
            }
        }
    }
}

fn run(context: &OpContext, request: &Value) -> Outcome<ServiceResult> {
    let call = read_call::<Arguments>(request)?;
    let (arguments, workspace) = (call.arguments, call.workspace);
    let principal = request.get("principal").and_then(Value::as_str).unwrap_or("").to_string();
    let snapshot = Snapshot::scan(&workspace, &|_, _| false)?;
    if let Some(expected) = &arguments.expected_revision
        && expected != &snapshot.revision
    {
        return Err(ServiceError::new("SCENARIO_SOURCE_STALE", "Scenario source revision changed"));
    }
    let (mut suite, suite_file_hash) = match (&arguments.suite, &arguments.suite_path) {
        (None, Some(path)) => {
            let (parsed, hash) = read_suite_file(&workspace, path)?;
            (parsed, Some(hash))
        }
        (Some(inline), None) => (inline.clone(), None),
        _ => return Err(ServiceError::new("invalid_request", "Specify exactly one inline suite or suitePath")),
    };
    validate_suite(&suite).map_err(|message| match &arguments.suite_path {
        Some(path) => {
            let (field, problem) = message.split_once(": ").unwrap_or(("(file)", message.as_str()));
            invalid_suite_file(path, field, problem)
        }
        None => ServiceError::new("invalid_request", message),
    })?;
    apply_defaults(&mut suite);
    let mut hashed = Map::new();
    hashed.insert("suite".into(), suite.clone());
    if let Some(hash) = &suite_file_hash {
        hashed.insert("suiteFileHash".into(), json!(hash));
    }
    let suite_hash = hash_canonical(&Value::Object(hashed));
    let cases = suite["cases"].as_array().cloned().unwrap_or_default();
    let suite_id = suite["id"].clone();
    let journal = Journal::from_request(request);
    let resumed = match &arguments.continuation {
        None => None,
        Some(token) => Some(read_token(journal.as_ref(), token)?),
    };
    let number = |value: &Value, key: &str| value[key].as_u64().unwrap_or(0);
    if let Some(resumed) = &resumed
        && (resumed["workspaceIdentity"] != json!(workspace.workspace_identity)
            || resumed["principal"] != json!(principal)
            || resumed["suiteHash"] != json!(suite_hash)
            || resumed["sourceRevision"] != json!(snapshot.revision)
            || number(resumed, "nextIndex") >= cases.len() as u64
            || number(resumed, "failed") + number(resumed, "unresolved") > number(resumed, "nextIndex"))
    {
        return Err(ServiceError::new("SCENARIO_CONTINUATION_STALE", "Continuation does not match the authorized suite and source revision"));
    }
    let start = resumed.as_ref().map(|resumed| number(resumed, "nextIndex")).unwrap_or(0) as usize;
    let end = cases.len().min(start + arguments.max_cases as usize);
    let mut completed_hash = match &resumed {
        Some(resumed) => resumed["completedHash"].as_str().unwrap_or("").to_string(),
        None => hash_canonical(&json!({ "suiteHash": suite_hash, "sourceRevision": snapshot.revision, "workspaceIdentity": workspace.workspace_identity })),
    };
    let evidence = analysis_source_evidence(&snapshot, None, &BTreeMap::new());
    let version = tool_version(&workspace);
    let mut case_results: Vec<Value> = Vec::new();
    for (index, item) in cases.iter().enumerate().take(end).skip(start) {
        if context.is_cancelled() {
            return Err(ServiceError::new("CANCELLED", "The operation was cancelled"));
        }
        let executed = execute_case(context, &workspace, &snapshot, item);
        let assertions = case_assertions(item["assertions"].as_array().map(Vec::as_slice).unwrap_or(&[]), &executed.output);
        let any = |status: &str| assertions.iter().any(|assertion| assertion["status"] == status);
        let status = if any("failed") {
            "failed"
        } else if any("unresolved") || executed.status == "unresolved" {
            "unresolved"
        } else if executed.status == "failed" {
            "failed"
        } else {
            "completed"
        };
        let mut case_report = Map::new();
        case_report.insert("schemaVersion".into(), json!("scenario-case.v1"));
        case_report.insert("suiteId".into(), suite_id.clone());
        case_report.insert("caseId".into(), item["id"].clone());
        case_report.insert("index".into(), json!(index));
        case_report.insert("domain".into(), item["domain"].clone());
        case_report.insert("sourceRevision".into(), json!(snapshot.revision));
        case_report.insert("status".into(), json!(status));
        case_report.insert("assertions".into(), json!(assertions));
        if let Some(reason) = &executed.reason {
            case_report.insert("reason".into(), json!(reason));
        }
        case_report.insert("output".into(), executed.output.clone());
        let case_report = Value::Object(case_report);
        let case_hash = hash_canonical(&case_report);
        let link = publish_report(
            &workspace,
            &version,
            &Report {
                name: format!("scenario-case-{}.json", &case_hash[..24]),
                content: format!("{}\n", canonical_json(&case_report)),
                kind: "scenario-case",
                schema_version: "scenario-case.v1",
                description: "Content-addressed suite case result",
                evidence: &evidence,
                before_revision: &snapshot.revision,
                after_revision: None,
                metadata: Some(json!({ "beforeRevision": snapshot.revision, "suiteHash": suite_hash, "caseId": item["id"] })),
            },
        )?;
        completed_hash = hash_canonical(&json!({ "prior": completed_hash, "caseId": item["id"], "caseHash": case_hash }));
        let views: Vec<&str> = item["views"].as_array().map(|views| views.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let mut entry = Map::new();
        entry.insert("id".into(), item["id"].clone());
        entry.insert("index".into(), json!(index));
        entry.insert("status".into(), json!(status));
        entry.insert("caseHash".into(), json!(case_hash));
        entry.insert("artifact".into(), link);
        if views.contains(&"summary") {
            entry.insert("assertions".into(), json!(assertions));
        }
        if views.contains(&"artifacts")
            && let Some(found) = at_path(&executed.output, &["artifacts"])
        {
            entry.insert("outputArtifacts".into(), found.clone());
        }
        if views.contains(&"diagnostics")
            && let Some(found) = at_path(&executed.output, &["diagnostics"])
        {
            entry.insert("diagnostics".into(), found.clone());
        }
        case_results.push(Value::Object(entry));
        let observed = crate::snapshot::observed_revision(&workspace)?;
        if observed != snapshot.revision {
            return Err(ServiceError::new("SCENARIO_SOURCE_STALE", "Source changed during suite execution"));
        }
    }
    let count = |status: &str| case_results.iter().filter(|case| case["status"] == status).count() as u64;
    let failed = resumed.as_ref().map(|resumed| number(resumed, "failed")).unwrap_or(0) + count("failed");
    let unresolved = resumed.as_ref().map(|resumed| number(resumed, "unresolved")).unwrap_or(0) + count("unresolved");
    let continuation = if end < cases.len() {
        let journal = journal
            .as_ref()
            .ok_or_else(|| ServiceError::new("SCENARIO_CONTINUATION_UNAVAILABLE", "Persistent server state is required for suite continuation"))?;
        Some(issue_token(
            journal,
            &json!({
                "version": 1,
                "workspaceIdentity": workspace.workspace_identity,
                "principal": principal,
                "suiteHash": suite_hash,
                "sourceRevision": snapshot.revision,
                "nextIndex": end,
                "completedHash": completed_hash,
                "failed": failed,
                "unresolved": unresolved,
            }),
        ))
    } else {
        None
    };
    let mut report = Map::new();
    report.insert("schemaVersion".into(), json!("scenario-suite-batch.v1"));
    report.insert("suiteId".into(), suite_id);
    report.insert("suiteHash".into(), json!(suite_hash));
    report.insert("sourceRevision".into(), json!(snapshot.revision));
    report.insert("start".into(), json!(start));
    report.insert("end".into(), json!(end));
    report.insert("total".into(), json!(cases.len()));
    report.insert("completedHash".into(), json!(completed_hash));
    report.insert("failed".into(), json!(failed));
    report.insert("unresolved".into(), json!(unresolved));
    report.insert("cases".into(), json!(case_results));
    if let Some(token) = &continuation {
        report.insert("continuation".into(), json!(token));
    }
    let report = Value::Object(report);
    let report_hash = hash_canonical(&report);
    let link = publish_report(
        &workspace,
        &version,
        &Report {
            name: format!("scenario-batch-{}.json", &report_hash[..24]),
            content: format!("{}\n", canonical_json(&report)),
            kind: "scenario-suite-batch",
            schema_version: "scenario-suite-batch.v1",
            description: "Revision-pinned suite batch and continuation evidence",
            evidence: &evidence,
            before_revision: &snapshot.revision,
            after_revision: None,
            metadata: Some(json!({ "beforeRevision": snapshot.revision, "suiteHash": suite_hash, "start": start, "end": end })),
        },
    )?;
    let mut data = Map::new();
    data.insert("sourceRevision".into(), json!(snapshot.revision));
    data.insert("suiteHash".into(), json!(suite_hash));
    data.insert("reportHash".into(), json!(report_hash));
    data.insert("start".into(), json!(start));
    data.insert("end".into(), json!(end));
    data.insert("total".into(), json!(cases.len()));
    data.insert("completed".into(), json!(end));
    data.insert("failed".into(), json!(failed));
    data.insert("unresolved".into(), json!(unresolved));
    data.insert("pending".into(), json!(cases.len() - end));
    if let Some(token) = &continuation {
        data.insert("continuation".into(), json!(token));
    }
    let mut result = ServiceResult::empty(&workspace.id, Value::Object(data));
    result.code = if continuation.is_some() {
        "SCENARIO_SUITE_PENDING"
    } else if failed > 0 || unresolved > 0 {
        "SCENARIO_SUITE_INCOMPLETE"
    } else {
        "SCENARIO_SUITE_PASSED"
    }
    .to_string();
    result.artifacts = vec![link];
    let displays: Vec<String> = snapshot.files.iter().map(|file| file.display_path.clone()).collect();
    result.set_inline_files_scanned(&displays);
    let passed = continuation.is_none() && failed == 0 && unresolved == 0;
    result.validation = json!({
        "passed": passed,
        "checks": [{
            "id": "suite-cases",
            "passed": passed,
            "message": if continuation.is_none() { "All requested cases were reported in this suite" } else { "Additional cases are pending under the authenticated continuation" },
        }],
    });
    Ok(result)
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.scenario_test", |context: &OpContext, request, _| -> OpResponse { answer(run(context, request)) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_the_rfc_4231_vectors() {
        assert_eq!(hex(&hmac_sha256(&[0x0b; 20], b"Hi There")), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // A key longer than the block is hashed first (test case 6).
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn base64url_round_trips_and_matches_node() {
        assert_eq!(base64url_encode(b"{\"a\":1}"), "eyJhIjoxfQ");
        assert_eq!(base64url_decode("eyJhIjoxfQ"), b"{\"a\":1}");
        assert_eq!(base64url_encode(&[0xfb, 0xff, 0xfe]), "-__-");
        assert_eq!(base64url_decode("-__-"), vec![0xfb, 0xff, 0xfe]);
        for length in 0..9 {
            let bytes: Vec<u8> = (0..length).map(|value: u8| value.wrapping_mul(37)).collect();
            assert_eq!(base64url_decode(&base64url_encode(&bytes)), bytes);
        }
    }

    fn payload() -> Value {
        json!({
            "version": 1,
            "workspaceIdentity": "a".repeat(64),
            "principal": "",
            "suiteHash": "b".repeat(64),
            "sourceRevision": "c".repeat(64),
            "nextIndex": 2,
            "completedHash": "d".repeat(64),
            "failed": 0,
            "unresolved": 1,
        })
    }

    #[test]
    fn a_token_signed_in_the_typescript_format_verifies_and_a_tampered_one_is_refused() {
        let journal = Journal::new((0..32).collect());
        let token = issue_token(&journal, &payload());
        // TypeScript: `${Buffer.from(canonicalJson(payload)).toString('base64url')}.${hmac hex}`.
        let (encoded, tag) = token.split_once('.').unwrap();
        assert_eq!(encoded, base64url_encode(canonical_json(&payload()).as_bytes()));
        assert_eq!(tag.len(), 64);
        assert_eq!(read_token(Some(&journal), &token).unwrap(), payload());
        // A flipped tag character.
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        assert_eq!(read_token(Some(&journal), &tampered).unwrap_err().code, "SCENARIO_CONTINUATION_INVALID");
        // A changed payload with the old tag.
        let mut changed = payload();
        changed["nextIndex"] = json!(3);
        let forged = format!("{}.{}", base64url_encode(canonical_json(&changed).as_bytes()), tag);
        assert_eq!(read_token(Some(&journal), &forged).unwrap_err().message, "Continuation authentication failed");
        // Another key.
        let other = Journal::new(vec![7; 32]);
        assert_eq!(read_token(Some(&other), &token).unwrap_err().code, "SCENARIO_CONTINUATION_INVALID");
        // Malformed shapes and no server state.
        assert_eq!(read_token(Some(&journal), "abc").unwrap_err().message, "Malformed continuation");
        assert_eq!(read_token(Some(&journal), "a.b.c").unwrap_err().message, "Malformed continuation");
        assert_eq!(read_token(None, &token).unwrap_err().code, "SCENARIO_CONTINUATION_UNAVAILABLE");
    }

    #[test]
    fn the_token_tag_is_the_hmac_of_the_canonical_payload() {
        let journal = Journal::new(vec![1; 32]);
        let expected = hex(&hmac_sha256(&[1; 32], canonical_json(&payload()).as_bytes()));
        assert_eq!(journal.authenticate(&payload()), expected);
        assert!(journal.verify(&payload(), &expected));
        assert!(!journal.verify(&payload(), &expected.to_uppercase()));
    }

    #[test]
    fn case_assertions_follow_the_object_and_array_path_rules() {
        let output = json!({ "status": "ok", "data": { "count": 3, "list": ["x", "y"] }, "none": null });
        let assertions = vec![
            json!({ "id": "a", "path": ["status"], "expected": "ok" }),
            json!({ "id": "b", "path": ["data", "count"], "expected": 4 }),
            json!({ "id": "c", "path": ["data", "missing"], "expected": 1 }),
            json!({ "id": "d", "path": ["data", "list", "1"], "expected": "y" }),
            json!({ "id": "e", "path": ["none"], "expected": null }),
        ];
        let statuses: Vec<String> = case_assertions(&assertions, &output).iter().map(|entry| entry["status"].as_str().unwrap().to_string()).collect();
        assert_eq!(statuses, ["passed", "failed", "unresolved", "passed", "passed"]);
    }
}
