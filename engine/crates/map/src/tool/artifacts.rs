//! Publishing a map tool's artifacts through the engine's artifact store.
//!
//! Ported from the artifact steps of `src/hoi4_agent_tools/map/tool-operations.ts`
//! (`mapArtifactSourceEvidence`, the provenance objects of `inspectMap`) and the calls it makes to
//! `ArtifactStore.withAtomicChunkedWrites` and `publicArtifactLink` of
//! `src/hoi4_agent_tools/core/artifacts.ts`, commit `b55a8aad`. The store is `hoi4-artifacts`.

use std::collections::BTreeMap;

use hoi4_artifacts::store::{ArtifactStore, ArtifactWrite, StoreLimits, StoreWorkspace, bounded_source_hash_evidence};
use hoi4_core::files::ScannedFile;
use serde_json::{Map, Value, json};

use super::result::ToolContext;
use crate::model::MapError;

/// The source hashes of a scan: the complete map, and the bounded evidence a provenance keeps.
pub struct SourceEvidence {
    pub complete: Value,
    bounded: Value,
}

/// `mapArtifactSourceEvidence`.
pub fn source_evidence(files: &[ScannedFile]) -> SourceEvidence {
    let mut complete = BTreeMap::new();
    for file in files {
        complete.insert(file.display_path.clone(), file.sha256.clone());
    }
    let bounded = bounded_source_hash_evidence(&complete);
    let mut object = Map::new();
    for (path, hash) in complete {
        object.insert(path, json!(hash));
    }
    SourceEvidence { complete: Value::Object(object), bounded }
}

impl SourceEvidence {
    /// A provenance of the inspect artifacts: kind, tool version, schema version, the bounded
    /// source hashes and the inventory in the metadata, after the caller's own metadata fields.
    pub fn provenance(&self, kind: &str, schema_version: &str, tool_version: &str, mut metadata: Map<String, Value>) -> Value {
        metadata.insert("sourceHashInventory".into(), self.bounded["inventory"].clone());
        json!({
            "kind": kind,
            "toolVersion": tool_version,
            "schemaVersion": schema_version,
            "sourceHashes": self.bounded["sourceHashes"],
            "metadata": metadata,
        })
    }
}

/// One artifact a tool publishes.
pub struct PendingArtifact {
    pub name: String,
    pub mime_type: String,
    pub content: Vec<u8>,
    pub provenance: Value,
    pub description: String,
}

/// Stores a tool's artifacts as one failure boundary in the workspace's artifact root.
pub struct ArtifactPublisher<'a> {
    context: &'a ToolContext,
}

fn store_error(error: hoi4_artifacts::error::StoreError) -> MapError {
    MapError::new(error.code, error.message, error.details.unwrap_or_else(|| json!({})))
}

impl<'a> ArtifactPublisher<'a> {
    pub fn new(context: &'a ToolContext) -> Self {
        Self { context }
    }

    /// [`Self::publish`] for writes without a description: name, MIME type, content, provenance.
    pub fn publish_without_descriptions(&self, pending: Vec<(String, &str, Vec<u8>, Value)>) -> Result<Vec<Value>, MapError> {
        let writes = pending
            .into_iter()
            .map(|(name, mime_type, content, provenance)| ArtifactWrite { name, mime_type: mime_type.to_string(), content, provenance, description: None })
            .collect();
        self.store(writes)
    }

    /// `withAtomicChunkedWrites`, then `publicArtifactLink` of each logical artifact, in order.
    pub fn publish(&self, pending: Vec<PendingArtifact>) -> Result<Vec<Value>, MapError> {
        let writes = pending
            .into_iter()
            .map(|p| ArtifactWrite { name: p.name, mime_type: p.mime_type, content: p.content, provenance: p.provenance, description: Some(p.description) })
            .collect();
        self.store(writes)
    }

    fn store(&self, writes: Vec<ArtifactWrite>) -> Result<Vec<Value>, MapError> {
        let workspace = &self.context.workspace;
        let store_workspace = StoreWorkspace {
            id: workspace.id.clone(),
            artifact_root: workspace.artifact_root.clone(),
            workspace_identity: workspace.workspace_identity.clone(),
            owner_identity: workspace.owner_identity.clone(),
        };
        let store = ArtifactStore::new(self.context.artifact_limits.unwrap_or_default());
        let (logical, _physical, created) = store.put_chunked(&store_workspace, &writes, None).map_err(store_error)?;
        if let Err(error) = store.commit(&store_workspace, &created) {
            let _ = store.release(&store_workspace, &created);
            return Err(store_error(error));
        }
        Ok(logical.iter().map(|stored| serde_json::to_value(&stored.link).unwrap_or(Value::Null)).collect())
    }
}

/// The store limits of the server's configuration, when the caller passes them.
pub fn limits_from(value: &Value) -> Option<StoreLimits> {
    Some(StoreLimits {
        max_bytes: value["maxBytes"].as_u64()?,
        max_entries: value["maxEntries"].as_u64()?,
        max_single_bytes: value["maxSingleBytes"].as_u64()?,
    })
}
