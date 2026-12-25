//! The engine operations of this crate.
//!
//! `gui.source_graph` is no MCP tool: it builds the source graph from the files the caller names,
//! so the parity test can hold the Rust graph against the TypeScript one before `tool.gui_inspect`
//! exists. It goes away with the TypeScript.

use std::sync::Arc;

use hoi4_core::ops::{OpResponse, Registry};
use hoi4_engine::symbol_index::RootKind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::GuiError;
use crate::source_graph::{SourceFile, build_gui_source_graph};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileRequest {
    absolute_path: String,
    display_path: String,
    relative_path: String,
    root_kind: String,
    load_order: i64,
    sha256: String,
    #[serde(default)]
    shadowed_by: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceGraphRequest {
    files: Vec<FileRequest>,
    #[serde(default)]
    additional_localisation_keys: Vec<String>,
    #[serde(default)]
    maximum_localisation_candidates: Option<usize>,
}

fn refusal(error: GuiError) -> OpResponse {
    let mut body = error.details.unwrap_or_default();
    body.insert("code".into(), json!(error.code));
    body.insert("message".into(), json!(error.message));
    OpResponse { result: Err(Value::Object(body)), payload: Vec::new() }
}

fn root_kind(name: &str) -> RootKind {
    match name {
        "game" => RootKind::Game,
        "dlc" => RootKind::Dlc,
        "dependency" => RootKind::Dependency,
        "fixture" => RootKind::Fixture,
        _ => RootKind::Mod,
    }
}

fn source_graph(request: &Value) -> Result<Vec<u8>, GuiError> {
    let request = SourceGraphRequest::deserialize(request).map_err(|error| GuiError::new("invalid_request", error.to_string()))?;
    let files = request
        .files
        .into_iter()
        .map(|file| {
            let bytes = std::fs::read(&file.absolute_path)
                .map_err(|error| GuiError::new("SOURCE_READ_FAILED", format!("{} could not be read: {error}", file.display_path)))?;
            Ok(SourceFile {
                root_kind: root_kind(&file.root_kind),
                display_path: file.display_path,
                relative_path: file.relative_path,
                load_order: file.load_order,
                sha256: file.sha256,
                bytes: Arc::new(bytes),
                shadowed: file.shadowed_by.is_some(),
            })
        })
        .collect::<Result<Vec<_>, GuiError>>()?;
    let graph = build_gui_source_graph(&files, &request.additional_localisation_keys, request.maximum_localisation_candidates)?;
    serde_json::to_vec(&graph).map_err(|error| GuiError::new("invalid_response", error.to_string()))
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("gui.source_graph", |_, request, _| match source_graph(request) {
        // The graph goes as payload: a response line is limited to 1 MiB.
        Ok(graph) => OpResponse::ok_with_payload(json!({}), graph),
        Err(error) => refusal(error),
    });
}
