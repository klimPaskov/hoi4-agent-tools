//! The request of a tool operation as the health tools read it.
//!
//! New in packet at5-health. `hoi4_core::tool::ToolRequest` carries the arguments and the resolved
//! workspace. The health tools also need the server configuration values the TypeScript service
//! reads from `engine.resolver.config()`; the server passes them as a top-level `config` object
//! beside `arguments` and `workspace` (see the packet report).

use std::path::PathBuf;

use hoi4_core::ops::OpResponse;
use hoi4_core::tool::ToolRequest;
use hoi4_engine::symbol_index::{Limits, Root, RootKind};
use serde_json::{Value, json};

/// A refusal with the upper-case code the TypeScript service throws.
#[derive(Debug, Clone)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        ToolError { code: code.to_string(), message: message.into(), details: None }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn into_response(self) -> OpResponse {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(details) = self.details {
            error["details"] = details;
        }
        OpResponse { result: Err(error), payload: Vec::new() }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

/// The folders of the workspace registration that name where a kind of file lives.
#[derive(Debug, Clone, Default)]
pub struct RegistrationRoots {
    pub localisation: Vec<String>,
    pub interface: Vec<String>,
    pub gfx: Vec<String>,
    pub map: Vec<String>,
    pub focus: Vec<String>,
    pub scripted_gui: Vec<String>,
    pub states: Vec<String>,
}

/// The resolved workspace of one call.
#[derive(Debug, Clone)]
pub struct View {
    pub id: String,
    pub mod_root: String,
    pub dependency_roots: Vec<String>,
    pub game_root: Option<String>,
    pub cache_root: String,
    pub dlc_layers: usize,
    pub roots: Vec<Root>,
    /// The `roots` of the workspace as the caller sent them, for requests to engine commands.
    pub raw_roots: Vec<Value>,
    /// `registration.roots`: the folders `defaultPatterns` adds.
    pub registration_roots: RegistrationRoots,
    pub script_docs_root: Option<String>,
    /// `registration.kind`: `mod`, `game` or another kind of workspace.
    pub registration_kind: String,
}

/// The server configuration values the tools read.
#[derive(Debug, Clone)]
pub struct Config {
    pub game_user_root: Option<String>,
    pub limits: Limits,
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn root_of(value: &Value) -> Option<Root> {
    let kind = match value.get("kind")?.as_str()? {
        "game" => RootKind::Game,
        "dlc" => RootKind::Dlc,
        "dependency" => RootKind::Dependency,
        "mod" => RootKind::Mod,
        "fixture" => RootKind::Fixture,
        _ => return None,
    };
    Some(Root {
        kind,
        path: PathBuf::from(value.get("path")?.as_str()?),
        load_order: value.get("loadOrder")?.as_i64()?,
        label: value.get("label").and_then(Value::as_str).map(str::to_string),
        replace_paths: string_list(value.get("replacePaths")),
    })
}

impl View {
    pub fn from_request(request: &ToolRequest) -> ToolResult<View> {
        let workspace = request.workspace.as_ref().ok_or_else(|| ToolError::new("WORKSPACE_CONTEXT_REQUIRED", "This tool needs a workspace"))?;
        let extra = &workspace.extra;
        let roots = extra.get("roots").and_then(Value::as_array).map(|items| items.iter().filter_map(root_of).collect()).unwrap_or_default();
        let registration_roots = extra.get("registration").and_then(|r| r.get("roots"));
        let script_docs_root = extra.get("scriptDocsRoot").and_then(Value::as_str).map(str::to_string);
        Ok(View {
            id: workspace.id.clone(),
            mod_root: workspace.mod_root.clone(),
            dependency_roots: workspace.dependency_roots.clone(),
            game_root: workspace.game_root.clone(),
            cache_root: workspace.cache_root.clone(),
            dlc_layers: workspace.dlc_layers.len(),
            roots,
            raw_roots: extra.get("roots").and_then(Value::as_array).cloned().unwrap_or_default(),
            registration_roots: RegistrationRoots {
                localisation: string_list(registration_roots.and_then(|r| r.get("localisation"))),
                interface: string_list(registration_roots.and_then(|r| r.get("interface"))),
                gfx: string_list(registration_roots.and_then(|r| r.get("gfx"))),
                map: string_list(registration_roots.and_then(|r| r.get("map"))),
                focus: string_list(registration_roots.and_then(|r| r.get("focus"))),
                scripted_gui: string_list(registration_roots.and_then(|r| r.get("scriptedGui"))),
                states: string_list(registration_roots.and_then(|r| r.get("states"))),
            },
            script_docs_root,
            registration_kind: extra.get("registration").and_then(|r| r.get("kind")).and_then(Value::as_str).unwrap_or("mod").to_string(),
        })
    }

    /// The roots of a given kind set, in the resolver's order.
    pub fn roots_of(&self, kinds: &[RootKind]) -> Vec<Root> {
        self.roots.iter().filter(|root| kinds.contains(&root.kind)).cloned().collect()
    }
}

impl Config {
    /// Reads the `config` object of the raw request frame.
    pub fn from_frame(frame: &Value) -> Config {
        let config = frame.get("config");
        let defaults = Limits::default();
        let limit = |name: &str, default: u64| config.and_then(|c| c.get(name)).and_then(Value::as_u64).unwrap_or(default);
        Config {
            game_user_root: config.and_then(|c| c.get("gameUserRoot")).and_then(Value::as_str).map(str::to_string),
            limits: Limits {
                max_files: limit("scanMaxFiles", defaults.max_files),
                max_bytes: limit("scanMaxBytes", defaults.max_bytes),
                max_file_bytes: limit("scanMaxFileBytes", defaults.max_file_bytes),
            },
        }
    }
}

/// Parses the frame into the tool request, the view and the configuration.
pub fn parse(frame: &Value) -> ToolResult<(ToolRequest, View, Config)> {
    let mut body = frame.clone();
    if let Some(map) = body.as_object_mut() {
        for key in ["id", "op", "payload", "config"] {
            map.remove(key);
        }
    }
    let request: ToolRequest = serde_json::from_value(body).map_err(|e| ToolError::new("INVALID_REQUEST", format!("invalid tool request: {e}")))?;
    let view = View::from_request(&request)?;
    let config = Config::from_frame(frame);
    Ok((request, view, config))
}
