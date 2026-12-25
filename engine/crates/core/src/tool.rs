//! The tool operation contract of the all-Rust server (ADR 0091, amendment of 2026-12-10).
//!
//! New in the parallel port; the field names follow `ResolvedWorkspace` in
//! `src/hoi4_agent_tools/core/workspace.ts`. Every MCP tool is answered by one engine operation
//! named [`tool_op_name`] (`tool.` and the tool name without the `hoi4.` prefix, for example
//! `tool.focus_inspect`), registered by the crate that owns the tool's domain. The server
//! validates the arguments against the tool's input schema, resolves the workspace, and calls the
//! operation with a [`ToolRequest`]. The operation answers the `OperationResult` object the
//! TypeScript service returns before `toolResult` shapes it for MCP (`core/operation-result.ts`),
//! or an error with the same upper-case code the TypeScript service throws. The server packet
//! owns the MCP shaping (text content, inline budgets, resource links), so a domain crate never
//! builds MCP content itself.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The prefix of every tool operation name.
pub const TOOL_OP_PREFIX: &str = "tool.";

/// The engine operation that answers an MCP tool: `hoi4.focus_inspect` and `focus_inspect` both
/// give `tool.focus_inspect`.
pub fn tool_op_name(tool: &str) -> String {
    let bare = tool.strip_prefix("hoi4.").or_else(|| tool.strip_prefix("hoi4_")).unwrap_or(tool);
    format!("{TOOL_OP_PREFIX}{bare}")
}

/// One installed DLC data folder, in load order (`DlcLayer` in `core/workspace.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcLayer {
    pub id: u32,
    pub folder: String,
    pub path: String,
}

/// The workspace a tool call runs in, as the server resolved and checked it. Every path is
/// canonical and inside a configured root; a tool operation never widens it. Fields the
/// TypeScript type has and this struct does not name are kept in `extra`.
///
/// The server fills `extra` with `registration`, `roots`, `fixtureRoot`, `wikiRoot`,
/// `scriptDocsRoot`, `scanLimits` (`maxFiles`, `maxBytes`, `maxFileBytes`), `artifactLimits`
/// (`maxBytes`, `maxEntries`, `maxSingleBytes`), `toolVersion` and, for an authenticated caller, `principal`. A tool that writes also gets the binding of the
/// rewrite journal: `rootFingerprint`, `serverStateRoot` and `journalKey`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolWorkspace {
    pub id: String,
    pub name: String,
    pub mod_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_root: Option<String>,
    #[serde(default)]
    pub dependency_roots: Vec<String>,
    #[serde(default)]
    pub dlc_layers: Vec<DlcLayer>,
    pub artifact_root: String,
    pub cache_root: String,
    pub write_enabled: bool,
    pub workspace_identity: String,
    pub owner_identity: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The body of a tool operation request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequest {
    /// The tool's arguments, already checked against its input schema.
    pub arguments: Value,
    /// The resolved workspace, absent for tools that need none (for example `hoi4.skill`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<ToolWorkspace>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_the_operation_of_a_tool() {
        assert_eq!(tool_op_name("hoi4.focus_inspect"), "tool.focus_inspect");
        assert_eq!(tool_op_name("hoi4_focus_inspect"), "tool.focus_inspect");
        assert_eq!(tool_op_name("skill"), "tool.skill");
    }

    #[test]
    fn reads_a_request_and_keeps_unnamed_workspace_fields() {
        let body = json!({
            "arguments": { "treeId": "x" },
            "workspace": {
                "id": "w", "name": "W", "modRoot": "/m", "artifactRoot": "/a", "cacheRoot": "/c",
                "writeEnabled": true, "workspaceIdentity": "i", "ownerIdentity": "o",
                "dlcLayers": [{ "id": 1, "folder": "dlc001", "path": "/g/dlc/dlc001" }],
                "roots": []
            }
        });
        let request: ToolRequest = serde_json::from_value(body.clone()).unwrap();
        let workspace = request.workspace.as_ref().unwrap();
        assert_eq!(workspace.mod_root, "/m");
        assert_eq!(workspace.dlc_layers[0].id, 1);
        assert_eq!(workspace.extra.get("roots"), Some(&json!([])));
        assert_eq!(serde_json::to_value(&request).unwrap()["workspace"]["roots"], json!([]));
    }
}
