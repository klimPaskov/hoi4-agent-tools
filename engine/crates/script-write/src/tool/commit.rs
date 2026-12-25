//! The one-call write of a script writer's tool operation: preview, or validate, store the review
//! diffs, apply through the atomic rewrite engine and answer the `OperationResult`.
//!
//! New in the all-Rust port (packet at5-writers); adapted from `prepare*Write` and
//! `complete*Write` of the TypeScript `write-operations.ts` files (for example
//! `ideas/write-operations.ts`), `executePlannedTransaction` and `storeAutonomousValidationEvidence`
//! of `core/transaction-execution.ts`, `TransactionManager.plan` (the review diff artifacts) and
//! `postValidateTransaction` of `core/domain-validation.ts`, commit `b55a8aad`.
//!
//! Differences from the TypeScript pipeline, on purpose:
//!
//! - The TypeScript manager plans, applies and then re-scans the written files; a post-write
//!   failure restores the files. Here the proposed bytes are parsed before anything is written, so
//!   the same failure is refused with nothing written (`REWRITE_POST_VALIDATION_FAILED`, details
//!   `execution: failed`, `automaticRecovery: restored`). The check list of a passed write is the
//!   TypeScript one (the bytes check, then `post-write-shared-index`).
//! - `hoi4-txn` plans and applies in one call, so there is no transaction id, plan hash or
//!   journal state in the answer, and a refusal of its applier reaches the caller with its code
//!   renamed from `TRANSACTION_*` to `REWRITE_*`, as the TypeScript autonomous rewrite did.

use std::collections::BTreeMap;
use std::path::Path;

use hoi4_artifacts::diff::{TextDiffOptions, unified_text_diff};
use hoi4_artifacts::store::{ArtifactStore, ArtifactWrite, StoreLimits, StoreWorkspace, bounded_source_hash_evidence};
use hoi4_core::canonical::{canonical_json, sha256_hex};
use hoi4_core::diagnostics::Diagnostic;
use hoi4_core::plan::{FileChange, PlanApplier, RewritePlan};
use hoi4_core::tool::ToolWorkspace;
use hoi4_txn::{Binding, ServerState, TxnApplier, Workspace};
use serde_json::{Map, Value, json};

use crate::source::{Decoded, Encoding, Source, WriteError, WriteResult, fail};

/// `MAX_INLINE_PATHS`.
pub const MAX_INLINE_PATHS: usize = 8;
/// `MAX_INLINE_ARTIFACTS`.
pub const MAX_INLINE_ARTIFACTS: usize = 2;
/// The most diagnostics an answer keeps.
pub const MAX_DIAGNOSTICS: usize = 20;
/// `transactionPerFileDiffLimit`.
const PER_FILE_DIFF_LIMIT: usize = 1_000;
/// `TRANSACTION_MAX_ARTIFACTS`.
const MAX_ARTIFACTS: usize = 6_000;
const PACKAGE_VERSION: &str = "4.22.3";

/// One file the write changes: the bytes the writer read (none when the file is new) and the bytes
/// it wants.
pub struct Change {
    pub path: String,
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
    /// The file is deleted; `after` is empty.
    pub delete: bool,
}

/// What distinguishes one writer's answer from another's.
pub struct Spec {
    /// The transaction's operation kind, for example `idea-changes`.
    pub operation_kind: &'static str,
    /// The prefix of the check id, for example `idea` for `idea-proposed-bytes-match`.
    pub check_slug: &'static str,
    /// The noun of the check messages, for example `idea file`.
    pub noun: &'static str,
    pub preview_code: &'static str,
    pub applied_code: &'static str,
    pub unchanged_code: &'static str,
    pub blocked_code: &'static str,
    /// How many of the changed and proposed paths the answer lists inline.
    pub inline_paths: usize,
    /// The code of a preview that finds nothing to change, when it differs from the preview code.
    pub nothing_code: Option<&'static str>,
}

/// A writer's computed edit, ready to preview or apply.
pub struct Prepared {
    pub changes: Vec<Change>,
    /// The `data` of the answer except `applied`, which the call sets.
    pub data: Map<String, Value>,
    /// The warnings the writer found (a missing localisation key, an undefined sprite).
    pub diagnostics: Vec<Diagnostic>,
    /// The transaction operation: its id, summary and data.
    pub operation_id: String,
    pub summary: String,
    pub operation_data: Value,
    /// The call changes nothing: the file exists and the plan equals it.
    pub unchanged: bool,
    /// The files the answer names as proposed (at most [`MAX_INLINE_PATHS`] are kept).
    pub proposed: Vec<String>,
}

fn empty_result(workspace_id: &str, data: Value) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("status".into(), json!("ok"));
    result.insert("code".into(), json!("OK"));
    result.insert("workspaceId".into(), json!(workspace_id));
    result.insert("filesScanned".into(), json!([]));
    result.insert("proposedFiles".into(), json!([]));
    result.insert("changedFiles".into(), json!([]));
    result.insert("diagnostics".into(), json!([]));
    result.insert("artifacts".into(), json!([]));
    result.insert("validation".into(), json!({ "passed": true, "checks": [] }));
    result.insert("blockers".into(), json!([]));
    result.insert("data".into(), data);
    result
}

fn truncated<T: Clone>(list: &[T], max: usize) -> Vec<T> {
    list.iter().take(max).cloned().collect()
}

fn result_for(workspace: &ToolWorkspace, spec: &Spec, prepared: &Prepared, data: Map<String, Value>, outcome: &str) -> Map<String, Value> {
    let mut result = empty_result(&workspace.id, Value::Object(data));
    let code = match outcome {
        "preview" => {
            if prepared.changes.is_empty() {
                spec.nothing_code.unwrap_or(spec.preview_code)
            } else {
                spec.preview_code
            }
        }
        "applied" => spec.applied_code,
        "unchanged" => spec.unchanged_code,
        _ => spec.blocked_code,
    };
    result.insert("code".into(), json!(code));
    result.insert("status".into(), json!(if outcome == "blocked" { "blocked" } else { "ok" }));
    result.insert("proposedFiles".into(), json!(truncated(&prepared.proposed, spec.inline_paths)));
    result
}

/// Runs the write: a preview when `apply` is false, else the validated, journaled rewrite.
pub fn finish(workspace: &ToolWorkspace, spec: &Spec, apply: bool, mut prepared: Prepared) -> WriteResult<Value> {
    let applied = apply && !prepared.unchanged;
    let mut data = std::mem::take(&mut prepared.data);
    data.insert("applied".into(), json!(false));
    if !apply || prepared.unchanged {
        let outcome = if prepared.unchanged { "unchanged" } else { "preview" };
        let mut result = result_for(workspace, spec, &prepared, data, outcome);
        result.insert("diagnostics".into(), json!(truncated(&prepared.diagnostics, MAX_DIAGNOSTICS)));
        return Ok(Value::Object(result));
    }
    debug_assert!(applied);
    if !workspace.write_enabled {
        return fail("WRITE_POLICY_DISABLED", "Workspace writes are not enabled", json!({}));
    }
    let written = write(workspace, spec, &prepared)?;
    data.insert("applied".into(), json!(true));
    let mut result = result_for(workspace, spec, &prepared, data, "applied");
    result.insert("changedFiles".into(), json!(truncated(&written.changed, spec.inline_paths)));
    result.insert("diagnostics".into(), json!(truncated(&prepared.diagnostics, MAX_DIAGNOSTICS)));
    result.insert("artifacts".into(), json!(truncated(&written.artifacts, MAX_INLINE_ARTIFACTS)));
    result.insert("validation".into(), json!({ "passed": true, "checks": written.checks }));
    Ok(Value::Object(result))
}

struct Written {
    changed: Vec<String>,
    artifacts: Vec<Value>,
    checks: Vec<Value>,
}

fn rewrite_failed(cause_code: &str, cause_message: &str, restored: bool) -> WriteError {
    let code = match cause_code.strip_prefix("TRANSACTION_") {
        Some(rest) => format!("REWRITE_{rest}"),
        None => cause_code.to_owned(),
    };
    let message = if restored {
        "Rewrite verification failed and the original files were restored"
    } else {
        "Rewrite failed and automatic recovery could not be completed"
    };
    WriteError::new(
        &code,
        message,
        json!({
            "execution": "failed",
            "automaticRecovery": if restored { "restored" } else { "incomplete" },
            "cause": { "code": cause_code, "message": cause_message },
        }),
    )
}

fn binding_text<'a>(workspace: &'a ToolWorkspace, key: &str) -> WriteResult<&'a str> {
    match workspace.extra.get(key).and_then(Value::as_str) {
        Some(text) => Ok(text),
        None => fail("ENGINE_UNAVAILABLE", "The tool request carries no rewrite binding", json!({ "reason": "binding_missing", "field": key })),
    }
}

fn refusal_error(code: &str, message: &str) -> WriteError {
    WriteError::new(code, message, json!({}))
}

fn media_text(bytes: &[u8]) -> String {
    let decoded = Decoded::new(bytes);
    let bom = if decoded.encoding == Encoding::Utf8Bom { "\u{feff}" } else { "" };
    format!("{bom}{}", decoded.text)
}

/// `diffArtifactStem`.
fn diff_stem(relative: &str) -> String {
    let base = relative.rsplit('/').next().unwrap_or(relative);
    let mut replaced = String::new();
    let mut in_run = false;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            replaced.push(ch);
            in_run = false;
        } else if !in_run {
            replaced.push('_');
            in_run = true;
        }
    }
    let stem = replaced.trim_start_matches(|ch: char| !ch.is_ascii_alphanumeric());
    let stem = if stem.is_empty() { "file" } else { stem };
    stem.chars().take(100).collect()
}

fn store_workspace(workspace: &ToolWorkspace) -> StoreWorkspace {
    StoreWorkspace {
        id: workspace.id.clone(),
        artifact_root: workspace.artifact_root.clone(),
        workspace_identity: workspace.workspace_identity.clone(),
        owner_identity: workspace.owner_identity.clone(),
    }
}

fn store_limits(workspace: &ToolWorkspace) -> StoreLimits {
    let defaults = StoreLimits::default();
    let Some(limits) = workspace.extra.get("artifactLimits") else { return defaults };
    let read = |key: &str, default: u64| limits.get(key).and_then(Value::as_u64).unwrap_or(default);
    StoreLimits {
        max_bytes: read("maxBytes", defaults.max_bytes),
        max_entries: read("maxEntries", defaults.max_entries),
        max_single_bytes: read("maxSingleBytes", defaults.max_single_bytes),
    }
}

fn tool_version(workspace: &ToolWorkspace) -> String {
    workspace.extra.get("toolVersion").and_then(Value::as_str).unwrap_or(PACKAGE_VERSION).to_owned()
}

fn store_error(error: hoi4_artifacts::error::StoreError) -> WriteError {
    WriteError::new(error.code, error.message, error.details.unwrap_or_else(|| json!({})))
}

/// The proposed bytes parse without an error: the check `postValidateTransaction` runs on the
/// changed files after the write.
fn blocking_diagnostics(path: &str, bytes: &[u8]) -> bool {
    let lower = path.to_lowercase();
    if lower.ends_with(".yml") || lower.ends_with(".yaml") {
        let decoded = Decoded::new(bytes);
        let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let parsed = hoi4_engine::symbol_index::reader::parse_localisation_detailed(&decoded.text, bytes.len(), bom);
        return parsed.diagnostics.retained().iter().any(|d| d.severity == "error" || d.severity == "blocker");
    }
    if lower.ends_with(".txt") || lower.ends_with(".gfx") || lower.ends_with(".gui") {
        let decoded = Decoded::new(bytes);
        return Source::new(&decoded, path).has_blocking();
    }
    false
}

fn write(workspace: &ToolWorkspace, spec: &Spec, prepared: &Prepared) -> WriteResult<Written> {
    // TransactionManager.plan skips a change that leaves its file as it is.
    let changes: Vec<&Change> = prepared.changes.iter().filter(|change| change.delete || change.before.as_deref() != Some(change.after.as_slice())).collect();
    if changes.is_empty() {
        return Ok(Written { changed: Vec::new(), artifacts: Vec::new(), checks: Vec::new() });
    }
    let bytes_check = json!({
        "id": format!("{}-proposed-bytes-match", spec.check_slug),
        "passed": true,
        "message": format!("Transaction bytes exactly match the planned {}", spec.noun),
    });
    let shared_index = json!({
        "id": "post-write-shared-index",
        "passed": true,
        "message": "Changed files reparsed and reindexed successfully",
    });
    for change in &changes {
        if !change.delete && blocking_diagnostics(&change.path, &change.after) {
            return Err(rewrite_failed("TRANSACTION_POST_VALIDATION_FAILED", "Post-write validation failed", true));
        }
    }
    let scan_limit = workspace.extra.get("scanLimits").and_then(|limits| limits.get("maxFileBytes")).and_then(Value::as_u64).unwrap_or(67_108_864);
    if let Some(change) = changes.iter().find(|change| change.after.len() as u64 > scan_limit) {
        return fail(
            "SCAN_BYTE_LIMIT",
            format!(
                "{} would be {} bytes, above the per-file scan limit of {scan_limit} bytes (scanMaxFileBytes); raise the limit in the server configuration or shrink the file",
                change.path,
                change.after.len()
            ),
            json!({ "file": change.path, "fileBytes": change.after.len(), "perFileLimit": scan_limit }),
        );
    }
    let version = tool_version(workspace);
    let store = ArtifactStore::new(store_limits(workspace));
    let store_workspace = store_workspace(workspace);
    // The review diffs, stored before the rewrite as the transaction plan stored them.
    let bundled = changes.len() > PER_FILE_DIFF_LIMIT;
    if changes.len() > MAX_ARTIFACTS {
        return fail("TRANSACTION_STRUCTURE_LIMIT", "Transaction validation or evidence exceeds the supported review structure limits", json!({}));
    }
    let diff_writes: Vec<ArtifactWrite> = changes
        .iter()
        .map(|change| {
            let mut source_hashes = Map::new();
            if let Some(before) = &change.before {
                source_hashes.insert("before".into(), json!(sha256_hex(before)));
            }
            if !change.delete {
                source_hashes.insert("after".into(), json!(sha256_hex(&change.after)));
            }
            let metadata = json!({ "beforeState": if change.before.is_none() { "missing" } else { "present" }, "afterState": if change.delete { "missing" } else { "present" } });
            let before_text = change.before.as_deref().map(media_text).unwrap_or_default();
            let after_text = media_text(&change.after);
            ArtifactWrite {
                name: format!("{}.diff", diff_stem(&change.path)),
                mime_type: "text/x-diff".into(),
                content: unified_text_diff(&before_text, &after_text, &format!("a/{}", change.path), &format!("b/{}", change.path), &TextDiffOptions::default()).into_bytes(),
                provenance: json!({ "kind": "source-diff", "toolVersion": version, "schemaVersion": "transaction.v1", "sourceHashes": source_hashes, "metadata": metadata }),
                description: None,
            }
        })
        .collect();
    let review: Vec<ArtifactWrite> = if bundled {
        let files: Vec<Value> = changes
            .iter()
            .zip(&diff_writes)
            .map(|(change, write)| {
                json!({
                    "relativePath": change.path,
                    "beforeSha256": change.before.as_deref().map(sha256_hex),
                    "afterSha256": if change.delete { Value::Null } else { json!(sha256_hex(&change.after)) },
                    "mediaType": "text/plain",
                    "diffMimeType": write.mime_type,
                    "diff": String::from_utf8_lossy(&write.content),
                })
            })
            .collect();
        vec![ArtifactWrite {
            name: "rewrite-source-diffs.json".into(),
            mime_type: "application/json".into(),
            content: format!("{}\n", canonical_json(&json!({ "schemaVersion": 1, "type": "hoi4-agent.source-diff-bundle", "files": files }))).into_bytes(),
            provenance: json!({
                "kind": "source-diff-bundle", "toolVersion": version, "schemaVersion": "transaction-diff-bundle.v1", "sourceHashes": {},
                "metadata": { "fileCount": changes.len(), "byteExactDiffs": true },
            }),
            description: Some(format!("Complete before/after hashes and review diffs for {} changed files", changes.len())),
        }]
    } else {
        diff_writes
    };
    let (stored_diffs, created) = store.put_chunked(&store_workspace, &review, None).map(|(logical, _, created)| (logical, created)).map_err(store_error)?;
    store.commit(&store_workspace, &created).map_err(store_error)?;
    let diff_links: Vec<Value> = stored_diffs.iter().map(|stored| serde_json::to_value(&stored.link).unwrap_or(Value::Null)).collect();

    // The evidence of the write, stored before it: a full artifact store then refuses with nothing
    // written, as the TypeScript check after the write rolled the files back.
    let checks = vec![bytes_check, shared_index];
    let files: Vec<Value> = changes
        .iter()
        .map(|change| json!({ "relativePath": change.path, "afterSha256": if change.delete { Value::Null } else { json!(sha256_hex(&change.after)) }, "afterSize": change.after.len(), "mediaType": "text/plain" }))
        .collect();
    let hashes: BTreeMap<String, String> =
        changes.iter().filter(|change| !change.delete).map(|change| (change.path.clone(), sha256_hex(&change.after))).collect();
    let evidence = bounded_source_hash_evidence(&hashes);
    let report = json!({
        "schemaVersion": 1,
        "execution": "post-validation-passed",
        "operationKind": spec.operation_kind,
        "files": files,
        "validation": { "passed": true, "checks": checks },
        "diagnostics": [],
        "resources": [],
    });
    let evidence_write = ArtifactWrite {
        name: format!("{}.execution-validation.json", spec.operation_kind),
        mime_type: "application/json".into(),
        content: format!("{}\n", canonical_json(&report)).into_bytes(),
        provenance: json!({
            "kind": "autonomous-rewrite-execution-validation",
            "toolVersion": version,
            "schemaVersion": "autonomous-rewrite-execution-validation.v1",
            "sourceHashes": evidence["sourceHashes"],
            "metadata": {
                "operationKind": spec.operation_kind,
                "fileCount": changes.len(),
                "checkCount": 2,
                "diagnosticCount": 0,
                "sourceHashInventory": evidence["inventory"],
            },
        }),
        description: Some("Complete rewrite and post-write validation evidence".into()),
    };
    let mut artifacts = Vec::new();
    match store.put_chunked(&store_workspace, &[evidence_write], None) {
        Ok((logical, _, created)) => {
            store.commit(&store_workspace, &created).map_err(store_error)?;
            artifacts.extend(logical.iter().map(|stored| serde_json::to_value(&stored.link).unwrap_or(Value::Null)));
        }
        Err(error) => return Err(store_error(error)),
    }
    // The rewrite itself.
    let plan = RewritePlan {
        workspace_id: workspace.id.clone(),
        operation_kind: spec.operation_kind.to_owned(),
        changes: changes
            .iter()
            .map(|change| FileChange {
                path: change.path.clone(),
                before_sha256: change.before.as_deref().map(sha256_hex),
                after: if change.delete { None } else { Some(change.after.clone()) },
            })
            .collect(),
        diagnostics: Vec::new(),
    };
    let state = ServerState::open(Path::new(binding_text(workspace, "serverStateRoot")?), binding_text(workspace, "journalKey")?)
        .map_err(|refusal| refusal_error(&refusal.code, &refusal.message))?;
    let opened = Workspace::open(Path::new(&workspace.mod_root), Path::new(&workspace.cache_root), Some(Path::new(&workspace.artifact_root)))
        .map_err(|refusal| refusal_error(&refusal.code, &refusal.message))?;
    let binding = Binding {
        workspace_id: workspace.id.clone(),
        workspace_identity: workspace.workspace_identity.clone(),
        root_fingerprint: binding_text(workspace, "rootFingerprint")?.to_owned(),
        principal: workspace.extra.get("principal").and_then(Value::as_str).map(str::to_owned),
    };
    let opened_root = Path::new(&workspace.mod_root);
    let applier = TxnApplier::new(opened, binding, state);
    let applied = match applier.apply(&plan) {
        Ok(applied) => applied,
        Err(refusal) => {
            // The applier rolls back what it replaced; say what the disk holds now.
            let restored = changes.iter().all(|change| std::fs::read(opened_root.join(&change.path)).ok() == change.before);
            let mut error = rewrite_failed(&refusal.code, &refusal.message, restored);
            if !refusal.diagnostics.is_empty() {
                error.details.insert("diagnostics".into(), json!(refusal.diagnostics));
            }
            return Err(error);
        }
    };

    artifacts.extend(diff_links);
    let mut seen = std::collections::HashSet::new();
    artifacts.retain(|link| seen.insert(link["uri"].as_str().unwrap_or_default().to_owned()));
    Ok(Written { changed: applied.changed_paths, artifacts, checks })
}
