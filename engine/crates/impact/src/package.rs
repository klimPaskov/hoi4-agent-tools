//! `tool.package_check`: a declarative package inventory, revision-pinned and linked as a report.
//!
//! Ported from `src/hoi4_agent_tools/package-check/service.ts` (`PackageAnalyzer.check`),
//! commit `ef3d2215`. No manifest field is interpreted as code.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use hoi4_core::canonical::{canonical_json, hash_canonical, sha256_hex};
use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::SymbolKind;
use hoi4_engine::symbol_index::reader::{Block, Entry, Value as Node, decode, parse_clausewitz_detailed, windows_1252_loss};
use hoi4_engine::workspace_paths::{Access, PathError, Root, resolve};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::artifact::{Report, analysis_source_evidence, publish_report};
use crate::impact::tool_version;
use crate::model::{validate_manifest, validate_suite};
use crate::semantic::{Semantic, scan_semantic_references};
use crate::snapshot::{Ref, Snapshot};
use crate::wire::{Outcome, ServiceError, ServiceResult, answer, read_call, slice_units};

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct Item {
    kind: String,
    id: String,
}

#[derive(Deserialize)]
struct Call {
    from: Item,
    to: Item,
}

#[derive(Deserialize)]
struct Registration {
    path: String,
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequiredCase {
    suite: String,
    case_id: String,
}

#[derive(Deserialize)]
struct Manifest {
    id: String,
    #[serde(default)]
    definitions: Vec<Item>,
    #[serde(default)]
    calls: Vec<Call>,
    #[serde(default)]
    registrations: Vec<Registration>,
    #[serde(default)]
    localisation: Vec<String>,
    #[serde(default)]
    assets: Vec<String>,
    #[serde(default, rename = "requiredCases")]
    required_cases: Vec<RequiredCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Arguments {
    manifest: Value,
    #[serde(default)]
    expected_revision: Option<String>,
}

#[derive(Clone)]
struct ItemResult {
    category: &'static str,
    id: String,
    status: &'static str,
    path: Option<String>,
    sha256: Option<String>,
    reason: Option<String>,
}

impl ItemResult {
    fn to_value(&self) -> Value {
        let mut value = serde_json::Map::new();
        value.insert("category".into(), json!(self.category));
        value.insert("id".into(), json!(self.id));
        value.insert("status".into(), json!(self.status));
        if let Some(path) = &self.path {
            value.insert("path".into(), json!(path));
        }
        if let Some(sha) = &self.sha256 {
            value.insert("sha256".into(), json!(sha));
        }
        if let Some(reason) = &self.reason {
            value.insert("reason".into(), json!(reason));
        }
        Value::Object(value)
    }
}

fn registration_present(bytes: &[u8], path: &str, token: &str) -> Option<bool> {
    let lower = path.to_lowercase();
    if ![".txt", ".gfx", ".gui", ".asset"].iter().any(|extension| lower.ends_with(extension)) {
        return None;
    }
    let (text, lossy) = decode(bytes);
    let loss = if lossy { windows_1252_loss(bytes) } else { None };
    let document = parse_clausewitz_detailed(&text, bytes.len(), loss.as_ref());
    if document.diagnostics.retained().iter().any(|diagnostic| diagnostic.severity == "error" || diagnostic.severity == "blocker") {
        return None;
    }
    fn visit_block(block: &Block<'_>, token: &str) -> bool {
        block.entries.iter().any(|entry| match entry {
            Entry::Scalar(scalar) => scalar.value == token,
            Entry::Block(inner) => visit_block(inner, token),
            Entry::Assignment(assignment) => {
                assignment.key.value == token
                    || match &assignment.value {
                        Node::Scalar(scalar) => scalar.value == token,
                        Node::Block(inner) => visit_block(inner, token),
                    }
            }
        })
    }
    Some(visit_block(&document.root, token))
}

fn indexed_checks(snapshot: &Snapshot, manifest: &Manifest) -> Vec<ItemResult> {
    let mut results = Vec::new();
    let semantic: Option<Semantic> =
        if manifest.calls.is_empty() { None } else { Some(scan_semantic_references(snapshot, crate::semantic::IMPACT_SEMANTIC_MAX_REFERENCES, false)) };
    let references: Vec<&Ref> = snapshot.index.references.iter().chain(semantic.iter().flat_map(|semantic| semantic.references.iter())).collect();
    let index = &snapshot.index;
    let kind_of = |text: &str| SymbolKind::parse(text);
    for definition in &manifest.definitions {
        let id = format!("{}:{}", definition.kind, definition.id);
        let Some(kind) = kind_of(&definition.kind) else {
            results.push(ItemResult {
                category: "definition",
                id,
                status: if snapshot.complete { "absent" } else { "unresolved" },
                path: None,
                sha256: None,
                reason: None,
            });
            continue;
        };
        let active = index.find(kind, &definition.id);
        let any = index.find_all(kind, Some(&definition.id)).next().is_some();
        let status = match active {
            None if any => "shadowed",
            None if snapshot.complete => "absent",
            None => "unresolved",
            Some(_) => "present",
        };
        let path = active.map(|symbol| snapshot.path(symbol.file).to_string());
        let sha = path.as_ref().and_then(|path| snapshot.file_by_display(path)).map(|file| file.sha256.clone());
        results.push(ItemResult { category: "definition", id, status, path, sha256: sha, reason: None });
    }
    for call in &manifest.calls {
        let id = format!("{}:{}->{}:{}", call.from.kind, call.from.id, call.to.kind, call.to.id);
        let from = kind_of(&call.from.kind).and_then(|kind| index.find(kind, &call.from.id));
        let to = kind_of(&call.to.kind).and_then(|kind| index.find(kind, &call.to.id));
        let from_path = from.map(|symbol| snapshot.path(symbol.file));
        let to_kind = kind_of(&call.to.kind);
        let reference = references.iter().find(|candidate| {
            candidate.from == call.from.id
                && Some(candidate.to_kind) == to_kind
                && candidate.to == call.to.id
                && Some(snapshot.path(candidate.file)) == from_path
        });
        let status = if from.is_none() || to.is_none() {
            if snapshot.complete { "absent" } else { "unresolved" }
        } else if reference.is_none() {
            if snapshot.complete && semantic.as_ref().is_none_or(|semantic| semantic.complete) { "absent" } else { "unresolved" }
        } else {
            "present"
        };
        results.push(ItemResult {
            category: "call",
            id,
            status,
            path: reference.map(|reference| snapshot.path(reference.file).to_string()),
            sha256: None,
            reason: None,
        });
    }
    for id in &manifest.localisation {
        let symbol = index.find(SymbolKind::Localisation, id).or_else(|| index.find(SymbolKind::Localisation, &format!("l_english:{id}")));
        results.push(ItemResult {
            category: "localisation",
            id: id.clone(),
            status: if symbol.is_some() {
                "present"
            } else if snapshot.complete {
                "absent"
            } else {
                "unresolved"
            },
            path: symbol.map(|symbol| snapshot.path(symbol.file).to_string()),
            sha256: None,
            reason: None,
        });
    }
    results
}

/// How a file read ended: the bytes, or the code the TypeScript error carried.
enum ReadFailure {
    Code(String),
    Other,
}

pub(crate) fn path_roots(workspace: &ToolWorkspace) -> Vec<Root> {
    let mut roots = Vec::new();
    if let Some(list) = workspace.extra.get("roots").and_then(Value::as_array) {
        for entry in list {
            let (Some(path), Some(kind)) = (entry.get("path").and_then(Value::as_str), entry.get("kind").and_then(Value::as_str)) else { continue };
            roots.push(Root {
                path: PathBuf::from(path),
                kind: kind.to_string(),
                load_order: entry.get("loadOrder").and_then(Value::as_i64).unwrap_or(0),
                writable: entry.get("writable").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    roots
}

fn read_file(workspace: &ToolWorkspace, roots: &[Root], relative: &str) -> Result<Vec<u8>, ReadFailure> {
    let kinds: Vec<String> = ["mod", "game", "dlc", "dependency", "fixture"].iter().map(|kind| kind.to_string()).collect();
    let reserved = vec![PathBuf::from(&workspace.artifact_root), PathBuf::from(&workspace.cache_root)];
    let resolved = match resolve(roots, Some(&kinds), &reserved, relative, Access::Read) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return Err(ReadFailure::Code("PATH_NOT_FOUND_IN_ROOTS".into())),
        Err(PathError::Refused(refusal)) => return Err(ReadFailure::Code(refusal.code.to_string())),
        Err(PathError::Io(_)) => return Err(ReadFailure::Other),
    };
    let metadata = std::fs::metadata(&resolved.path).map_err(|_| ReadFailure::Other)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(ReadFailure::Code("PACKAGE_FILE_LIMIT".into()));
    }
    std::fs::read(&resolved.path).map_err(|_| ReadFailure::Other)
}

fn failure_status(failure: &ReadFailure) -> &'static str {
    match failure {
        ReadFailure::Code(code) if code == "PATH_NOT_FOUND_IN_ROOTS" => "absent",
        _ => "unresolved",
    }
}

fn check(request: &Value) -> Outcome<ServiceResult> {
    let call = read_call::<Arguments>(request)?;
    let (arguments, workspace) = (call.arguments, call.workspace);
    validate_manifest(&arguments.manifest).map_err(|message| ServiceError::new("invalid_request", message))?;
    let snapshot = Snapshot::scan(&workspace, &|_, _| false)?;
    check_in(&workspace, &snapshot, &arguments.manifest, arguments.expected_revision.as_deref())
}

/// `PackageAnalyzer.check` on a snapshot already scanned (the scenario suite reuses it per case).
pub(crate) fn check_in(workspace: &ToolWorkspace, snapshot: &Snapshot, manifest_value: &Value, expected_revision: Option<&str>) -> Outcome<ServiceResult> {
    let manifest_value = manifest_value.clone();
    let manifest: Manifest = serde_json::from_value(manifest_value.clone()).map_err(|error| ServiceError::new("invalid_request", error.to_string()))?;
    if let Some(expected) = expected_revision
        && expected != snapshot.revision
    {
        return Err(ServiceError::new("PACKAGE_SOURCE_STALE", "Package source revision changed")
            .with("expectedRevision", expected)
            .with("observedRevision", snapshot.revision.as_str()));
    }
    let mut results = indexed_checks(snapshot, &manifest);
    let roots = path_roots(workspace);
    for registration in &manifest.registrations {
        let id = format!("{}:{}", registration.path, registration.token);
        match read_file(workspace, &roots, &registration.path) {
            Ok(bytes) => {
                let present = registration_present(&bytes, &registration.path, &registration.token);
                results.push(ItemResult {
                    category: "registration",
                    id,
                    status: match present {
                        None => "unresolved",
                        Some(true) => "present",
                        Some(false) => "absent",
                    },
                    path: Some(registration.path.clone()),
                    sha256: Some(sha256_hex(&bytes)),
                    reason: present.is_none().then(|| "PACKAGE_REGISTRATION_UNSUPPORTED_SOURCE".to_string()),
                });
            }
            Err(failure) => results.push(ItemResult {
                category: "registration",
                id,
                status: failure_status(&failure),
                path: None,
                sha256: None,
                reason: Some(match &failure {
                    ReadFailure::Code(code) => code.clone(),
                    ReadFailure::Other => "PACKAGE_FILE_READ".to_string(),
                }),
            }),
        }
    }
    for asset in &manifest.assets {
        match read_file(workspace, &roots, asset) {
            Ok(bytes) => results.push(ItemResult {
                category: "asset",
                id: asset.clone(),
                status: "present",
                path: Some(asset.clone()),
                sha256: Some(sha256_hex(&bytes)),
                reason: None,
            }),
            Err(failure) => results.push(ItemResult {
                category: "asset",
                id: asset.clone(),
                status: failure_status(&failure),
                path: None,
                sha256: None,
                reason: Some(match &failure {
                    ReadFailure::Code(code) => code.clone(),
                    ReadFailure::Other => "PACKAGE_FILE_READ".to_string(),
                }),
            }),
        }
    }
    for required in &manifest.required_cases {
        let id = format!("{}:{}", required.suite, required.case_id);
        let outcome: Result<(Vec<u8>, bool), ReadFailure> = read_file(workspace, &roots, &required.suite).and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let parsed: Value = serde_json::from_str(&text).map_err(|_| ReadFailure::Code("PACKAGE_SUITE_INVALID".into()))?;
            let ids = validate_suite(&parsed).map_err(|_| ReadFailure::Code("PACKAGE_SUITE_INVALID".into()))?;
            let found = ids.iter().any(|case| case == &required.case_id);
            Ok((bytes, found))
        });
        match outcome {
            Ok((bytes, found)) => results.push(ItemResult {
                category: "required_case",
                id,
                status: if found { "present" } else { "absent" },
                path: Some(required.suite.clone()),
                sha256: Some(sha256_hex(&bytes)),
                reason: None,
            }),
            Err(failure) => results.push(ItemResult {
                category: "required_case",
                id,
                status: failure_status(&failure),
                path: None,
                sha256: None,
                reason: Some(match &failure {
                    ReadFailure::Code(code) => code.clone(),
                    ReadFailure::Other => "PACKAGE_SUITE_INVALID".to_string(),
                }),
            }),
        }
    }
    let complete = snapshot.complete && results.iter().all(|item| item.status == "present");
    let report = json!({
        "schemaVersion": "package-check.v1",
        "packageId": manifest.id,
        "sourceRevision": snapshot.revision,
        "manifestHash": hash_canonical(&manifest_value),
        "items": results.iter().map(ItemResult::to_value).collect::<Vec<_>>(),
        "complete": complete,
    });
    let report_hash = hash_canonical(&report);
    let evidence = analysis_source_evidence(snapshot, None, &BTreeMap::new());
    let link = publish_report(
        workspace,
        &tool_version(workspace),
        &Report {
            name: format!("package-{}.json", &report_hash[..24]),
            content: format!("{}\n", canonical_json(&report)),
            kind: "package-check",
            schema_version: "package-check.v1",
            description: "Revision-pinned package connection inventory",
            evidence: &evidence,
            before_revision: &snapshot.revision,
            after_revision: None,
            metadata: None,
        },
    )?;
    let missing: Vec<&ItemResult> = results.iter().filter(|item| item.status != "present").collect();
    let count = |status: &str| results.iter().filter(|item| item.status == status).count();
    let not_present: Vec<Value> = missing
        .iter()
        .take(32)
        .map(|item| {
            let mut entry = serde_json::Map::new();
            entry.insert("category".into(), json!(item.category));
            entry.insert("id".into(), json!(slice_units(&item.id, 1024)));
            entry.insert("status".into(), json!(item.status));
            if let Some(reason) = &item.reason {
                entry.insert("reason".into(), json!(slice_units(reason, 256)));
            }
            if let Some(path) = &item.path {
                entry.insert("path".into(), json!(slice_units(path, 1024)));
            }
            Value::Object(entry)
        })
        .collect();
    let mut result = ServiceResult::empty(
        &workspace.id,
        json!({
            "sourceRevision": snapshot.revision,
            "reportHash": report_hash,
            "complete": complete,
            "items": results.len(),
            "present": count("present"),
            "absent": count("absent"),
            "shadowed": count("shadowed"),
            "unresolved": count("unresolved"),
            "notPresent": not_present,
            "notPresentTruncated": missing.len() > 32,
        }),
    );
    result.code = if complete { "PACKAGE_CHECK_PASSED" } else { "PACKAGE_CHECK_INCOMPLETE" }.to_string();
    result.artifacts = vec![link];
    let mut seen = HashSet::new();
    let inline: Vec<String> = results.iter().filter_map(|item| item.path.clone()).filter(|path| seen.insert(path.clone())).collect();
    result.set_inline_files_scanned(&inline);
    result.validation = json!({
        "passed": complete,
        "checks": [{
            "id": "package-connections",
            "passed": complete,
            "message": if complete { "Every declared package connection is present" } else { "A declared package connection is absent, shadowed, or unresolved" },
        }],
    });
    Ok(result)
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.package_check", |_: &OpContext, request, _| -> OpResponse { answer(check(request)) });
}
