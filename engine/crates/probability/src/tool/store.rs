//! Artifacts of a tool call, through `hoi4-artifacts`.
//!
//! Ported from the calls the TypeScript services make on `CoreEngine.artifacts`
//! (`putChunked`, `withAtomicChunkedWrites`, `list`, `readLogical`, `available`) and from
//! `publicArtifactLink` of `core/artifacts.ts`.

use std::sync::OnceLock;

use hoi4_artifacts::error::StoreError;
use hoi4_artifacts::store::{ArtifactLink, ArtifactStore, ArtifactWrite, StoreLimits, StoreWorkspace};
use serde_json::Value;

use super::{ToolCtx, ToolError, ToolResult};

fn store() -> &'static ArtifactStore {
    static STORE: OnceLock<ArtifactStore> = OnceLock::new();
    STORE.get_or_init(|| ArtifactStore::new(StoreLimits::default()))
}

pub fn store_error(error: StoreError) -> ToolError {
    ToolError {
        code: error.code.to_string(),
        message: error.message,
        details: error.details.and_then(|details| details.as_object().cloned()).unwrap_or_default(),
    }
}

/// The workspace identity the store checks every manifest against.
pub fn store_workspace(ctx: &ToolCtx) -> StoreWorkspace {
    StoreWorkspace {
        id: ctx.workspace.id.clone(),
        artifact_root: ctx.workspace.artifact_root.clone(),
        workspace_identity: ctx.workspace.workspace_identity.clone(),
        owner_identity: ctx.workspace.owner_identity.clone(),
    }
}

/// An artifact to write: `ArtifactWrite` of `core/artifacts.ts`.
pub fn write(name: &str, mime_type: &str, content: Vec<u8>, provenance: Value, description: Option<&str>) -> ArtifactWrite {
    ArtifactWrite { name: name.to_string(), mime_type: mime_type.to_string(), content, provenance, description: description.map(str::to_string) }
}

/// `withAtomicChunkedWrites` with a callback that returns the logical artifacts: the writes are one
/// failure boundary, and the public links come back in the caller's order.
pub fn put_logical(ctx: &ToolCtx, writes: &[ArtifactWrite]) -> ToolResult<Vec<ArtifactLink>> {
    let workspace = store_workspace(ctx);
    let store = store();
    let (logical, _, created) = store.put_chunked(&workspace, writes, Some(&[])).map_err(store_error)?;
    store.commit(&workspace, &created).map_err(store_error)?;
    Ok(logical.into_iter().map(|artifact| artifact.link).collect())
}

/// `ArtifactStore.putChunked` for one artifact.
pub fn put_one(ctx: &ToolCtx, write: ArtifactWrite) -> ToolResult<ArtifactLink> {
    let mut links = put_logical(ctx, &[write])?;
    links.pop().ok_or_else(|| ToolError::new("ARTIFACT_BATCH_EMPTY", "Artifact batch returned no result"))
}

/// `ArtifactStore.available`: every URI is still stored.
pub fn available(ctx: &ToolCtx, uris: &[String]) -> ToolResult<bool> {
    store().available(&store_workspace(ctx), uris).map_err(store_error)
}

/// `ArtifactStore.list`: every artifact of the workspace, sorted by URI.
pub fn list(ctx: &ToolCtx) -> ToolResult<Vec<ArtifactLink>> {
    store().list(&store_workspace(ctx)).map_err(store_error)
}

/// `ArtifactStore.readLogical`: the bytes of a logical artifact (chunks joined).
pub fn read_logical(ctx: &ToolCtx, uri: &str, mime_type: &str, max_bytes: u64, max_chunks: usize) -> ToolResult<Vec<u8>> {
    store().read_logical(&store_workspace(ctx), uri, mime_type, max_bytes, max_chunks).map(|read| read.bytes).map_err(store_error)
}

/// The link as the tool result carries it (`publicArtifactLink`).
pub fn public_link(link: &ArtifactLink) -> Value {
    serde_json::to_value(link).expect("an artifact link serializes")
}
