//! The revision-pinned report an analysis links: its provenance, evidence and storage.
//!
//! Adapted from `src/hoi4_agent_tools/core/analysis-evidence.ts` (`analysisSourceEvidence`) and the
//! `putChunked` call and `publicArtifactLink` of the four services. The store is the engine's
//! `hoi4-artifacts` store, which writes the same manifests as the TypeScript one.

use std::collections::BTreeMap;

use hoi4_artifacts::error::StoreError;
use hoi4_artifacts::store::{ArtifactStore, ArtifactWrite, StoreLimits, StoreWorkspace, bounded_source_hash_evidence};
use hoi4_core::tool::ToolWorkspace;
use serde_json::{Map, Value, json};

use crate::snapshot::Snapshot;
use crate::wire::{Outcome, ServiceError};

/// `analysisSourceEvidence`: binds a report to every source of both compared revisions.
pub fn analysis_source_evidence(before: &Snapshot, after: Option<&Snapshot>, additional: &BTreeMap<String, String>) -> Value {
    let mut hashes: BTreeMap<String, String> = BTreeMap::new();
    for file in &before.files {
        hashes.insert(format!("before:{}", file.display_path), file.sha256.clone());
    }
    if let Some(after) = after {
        for file in &after.files {
            hashes.insert(format!("after:{}", file.display_path), file.sha256.clone());
        }
    }
    for (path, hash) in additional {
        hashes.insert(path.clone(), hash.clone());
    }
    bounded_source_hash_evidence(&hashes)
}

pub fn service_error(error: StoreError) -> ServiceError {
    let mut result = ServiceError::new(error.code, error.message);
    match error.details {
        Some(Value::Object(fields)) => result.details.extend(fields),
        Some(other) => {
            result.details.insert("details".into(), other);
        }
        None => {}
    }
    result
}

fn store_limits(workspace: &ToolWorkspace) -> StoreLimits {
    let mut limits = StoreLimits::default();
    if let Some(configured) = workspace.extra.get("artifactLimits") {
        let read = |key: &str| configured.get(key).and_then(Value::as_u64);
        limits.max_bytes = read("maxBytes").unwrap_or(limits.max_bytes);
        limits.max_entries = read("maxEntries").unwrap_or(limits.max_entries);
        limits.max_single_bytes = read("maxSingleBytes").unwrap_or(limits.max_single_bytes);
    }
    limits
}

/// The report to publish: its name, bytes and provenance.
pub struct Report<'a> {
    pub name: String,
    pub content: String,
    pub kind: &'a str,
    pub schema_version: &'a str,
    pub description: &'a str,
    pub evidence: &'a Value,
    pub before_revision: &'a str,
    pub after_revision: Option<&'a str>,
    /// The whole metadata object, when the report does not use the source-inventory metadata.
    pub metadata: Option<Value>,
}

/// `putChunked` of one JSON report, then the commit of its batch. Returns `publicArtifactLink`.
pub fn publish_report(workspace: &ToolWorkspace, tool_version: &str, report: &Report<'_>) -> Outcome<Value> {
    let store_workspace = StoreWorkspace {
        id: workspace.id.clone(),
        artifact_root: workspace.artifact_root.clone(),
        workspace_identity: workspace.workspace_identity.clone(),
        owner_identity: workspace.owner_identity.clone(),
    };
    let mut metadata = Map::new();
    if let Some(Value::Object(given)) = &report.metadata {
        metadata = given.clone();
    } else {
        metadata.insert("beforeRevision".into(), json!(report.before_revision));
        if let Some(after) = report.after_revision {
            metadata.insert("afterRevision".into(), json!(after));
        }
        metadata.insert("sourceInventory".into(), report.evidence["inventory"].clone());
    }
    let write = ArtifactWrite {
        name: report.name.clone(),
        mime_type: "application/json".into(),
        content: report.content.clone().into_bytes(),
        provenance: json!({
            "kind": report.kind,
            "toolVersion": tool_version,
            "schemaVersion": report.schema_version,
            "sourceHashes": report.evidence["sourceHashes"],
            "metadata": Value::Object(metadata),
        }),
        description: Some(report.description.to_string()),
    };
    let store = ArtifactStore::new(store_limits(workspace));
    let (logical, _physical, created) = store.put_chunked(&store_workspace, &[write], None).map_err(service_error)?;
    let link = logical.first().ok_or_else(|| ServiceError::new("INTERNAL_ERROR", "Artifact batch returned no result"))?.link.clone();
    store.commit(&store_workspace, &created).map_err(service_error)?;
    serde_json::to_value(&link).map_err(|error| ServiceError::new("INTERNAL_ERROR", error.to_string()))
}
