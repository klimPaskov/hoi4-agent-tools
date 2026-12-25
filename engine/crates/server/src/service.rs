//! The HOI4 Agent Tools MCP service: the handshake, the tool list of the Node server, and tool
//! calls checked against the Node input schemas, resolved to a workspace and answered by the
//! `tool.<name>` engine operation.
//!
//! Ported from `src/hoi4_agent_tools/mcp/server/create.ts` (capabilities, instructions),
//! `request-lifecycle.ts` (the order: startup failure, lenient arguments, schema check, call),
//! `tool-profiles.ts` (profiles and their instruction sentence), `startup-failure.ts`,
//! `core/operation-context.ts` (`resolveOperationWorkspaceForSource`, `requireOperationScope`),
//! the documentation fallback of `reference/operations.ts`, `mcp/prompts/probability.ts` and the
//! unknown-tool answer of `@modelcontextprotocol/sdk` 1.32.1 (`McpServer`), commit b55a8aad. The
//! tool list, resources, prompts and input schemas are not retyped: they are the Node server's
//! own answers, exported by `scripts/export-node-surface.ts` into `fixtures/node-surface.json`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use hoi4_core::ops::{OpContext, OpDispatch, OpResponse, Registry};
use hoi4_core::tool::{ToolWorkspace, tool_op_name};
use serde_json::{Map, Value, json};

use crate::arguments::{invalid_arguments_error, normalize_tool_arguments};
use crate::jsonrpc::{CallerContext, INTERNAL_ERROR, INVALID_PARAMS, METHOD_NOT_FOUND, McpService, MessageKind, classify, error_response};
use crate::protocol::negotiate;
use crate::resources::read_artifact;
use crate::shaping::{ToolError, ToolImage, error_result, tool_result};
use crate::workspace::{CURRENT_WORKSPACE_ID, ResolvedWorkspace, Workspaces};
use crate::zod::{SchemaTable, THROWN, Validator};

/// The version of the server is the one of the npm package it ships in.
const PACKAGE: &str = include_str!("../../../../package.json");
/// The Node server's surface, exported from its own answers.
const NODE_SURFACE: &str = include_str!("../fixtures/node-surface.json");

pub const PROFILES: [&str; 3] = ["core", "map", "advanced"];
pub const PROFILES_ENV: &str = "HOI4_AGENT_TOOLS_PROFILES";
const DOCS_WORKSPACE_ID: &str = "docs";
const FETCH_DOCS_FIX: &str = "Run `hoi4-agent-tools-setup --fetch-docs` once to install the HOI4 wiki pages for documentation search";

const CORE_TOOLS: [&str; 13] = [
    "hoi4.skill",
    "hoi4.reference_search",
    "hoi4.reference_read",
    "hoi4.reference_context",
    "hoi4.source_lookup",
    "hoi4.script_validate",
    "hoi4.script_guard",
    "hoi4.error_log",
    "hoi4.explain_error",
    "hoi4.mod_health",
    "hoi4.mod_index",
    "hoi4.localisation_inspect",
    "hoi4.localisation_write",
];
const DOCUMENTATION_TOOLS: [&str; 3] = ["hoi4.reference_search", "hoi4.reference_read", "hoi4.reference_context"];
const SOURCE_RESOLVING_TOOLS: [&str; 3] = ["hoi4.focus_inspect", "hoi4.focus_render", "hoi4.focus_rewrite"];
const JOB_TOOLS: [&str; 2] = ["hoi4.job_inspect", "hoi4.job_cancel"];

/// The Node surface: tool list, schemas, prompts, resources and handshake.
pub struct Surface {
    pub server_info: Value,
    pub capabilities: Value,
    pub base_instructions: String,
    pub tools: Vec<Value>,
    pub prompts: Vec<Value>,
    pub resources: Vec<Value>,
    pub resource_templates: Vec<Value>,
    pub examples: Map<String, Value>,
    pub domain_tools: BTreeSet<String>,
    pub mutation_tools: BTreeSet<String>,
    pub validator: Validator,
}

fn string_set(value: &Value) -> BTreeSet<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

impl Surface {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut value: Value = serde_json::from_str(text).map_err(|error| format!("the Node surface does not parse: {error}"))?;
        let schemas: SchemaTable = serde_json::from_value(value["schemas"].take()).map_err(|error| format!("the schema table does not parse: {error}"))?;
        let initialize = &value["initialize"];
        Ok(Self {
            server_info: initialize["serverInfo"].clone(),
            capabilities: initialize["capabilities"].clone(),
            base_instructions: initialize["instructions"]["all"].as_str().unwrap_or_default().to_owned(),
            tools: value["tools"].as_array().cloned().unwrap_or_default(),
            prompts: value["prompts"].as_array().cloned().unwrap_or_default(),
            resources: value["resources"].as_array().cloned().unwrap_or_default(),
            resource_templates: value["resourceTemplates"].as_array().cloned().unwrap_or_default(),
            examples: value["examples"].as_object().cloned().unwrap_or_default(),
            domain_tools: string_set(&value["domainTools"]),
            mutation_tools: string_set(&value["mutationTools"]),
            validator: Validator::new(schemas),
        })
    }

    /// The embedded surface, parsed once.
    pub fn embedded() -> &'static Surface {
        static SURFACE: OnceLock<Surface> = OnceLock::new();
        SURFACE.get_or_init(|| {
            let mut surface = Surface::parse(NODE_SURFACE).expect("the embedded Node surface parses");
            let package: Value = serde_json::from_str(PACKAGE).expect("package.json parses");
            surface.server_info["version"] = package["version"].clone();
            surface
        })
    }
}

/// `profilesOf`.
pub fn profiles_of(name: &str) -> &'static [&'static str] {
    if !name.starts_with("hoi4.") {
        return &PROFILES;
    }
    if CORE_TOOLS.contains(&name) {
        &["core"]
    } else if matches!(name, "hoi4.map_inspect" | "hoi4.map_rewrite") {
        &["map"]
    } else if JOB_TOOLS.contains(&name) {
        &["map", "advanced"]
    } else {
        &["advanced"]
    }
}

/// `parseProfilesEnv`: `None` when unset or blank; an error names unknown profiles.
pub fn parse_profiles(value: Option<&str>) -> Result<Option<Vec<String>>, String> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else { return Ok(None) };
    let names: Vec<String> = value
        .split(|character: char| character == ',' || character.is_whitespace())
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    let unknown: Vec<&String> = names.iter().filter(|name| !PROFILES.contains(&name.as_str()) && name.as_str() != "all").collect();
    if !unknown.is_empty() {
        return Err(format!(
            "{PROFILES_ENV} names unknown profiles: {}; use core, map, advanced, all",
            unknown.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(Some(names))
}

/// `resolveProfiles`: the profiles in the order the selection names them.
pub fn resolve_profiles(selection: Option<&[String]>) -> Vec<&'static str> {
    match selection {
        None => PROFILES.to_vec(),
        Some(names) if names.iter().any(|name| name == "all") => PROFILES.to_vec(),
        Some(names) => {
            let mut out: Vec<&'static str> = Vec::new();
            for name in names {
                if let Some(profile) = PROFILES.iter().find(|profile| **profile == name.as_str())
                    && !out.contains(profile)
                {
                    out.push(profile);
                }
            }
            out
        }
    }
}

/// `profileInstructions`.
pub fn profile_instructions(profiles: &[&str]) -> String {
    let missing: Vec<&str> = PROFILES.iter().copied().filter(|profile| !profiles.contains(profile)).collect();
    if missing.is_empty() {
        return String::new();
    }
    let kinds: Vec<&str> =
        missing.iter().map(|profile| if *profile == "map" { "world maps" } else { "focus, GUI, event, technology, probability and other editors" }).collect();
    format!(
        " This session lists the {} tools; the {} tools ({}) need {PROFILES_ENV}={} in the client's server entry.",
        profiles.join(" and "),
        missing.join(" and "),
        kinds.join("; "),
        PROFILES.join(",")
    )
}

/// What an operation answered: the operation result, inline images and the compact flag.
struct OperationAnswer {
    result: Value,
    images: Vec<ToolImage>,
    compact: Option<bool>,
    /// A finished MCP tool result the operation stored earlier (a completed job's), sent as it is.
    tool_result: Option<Value>,
}

fn read_answer(value: Value) -> Result<OperationAnswer, ToolError> {
    if value.get("status").is_some() {
        return Ok(OperationAnswer { result: value, images: Vec::new(), compact: None, tool_result: None });
    }
    if let Some(stored) = value.get("toolResult").filter(|stored| stored.is_object()) {
        return Ok(OperationAnswer { result: Value::Null, images: Vec::new(), compact: None, tool_result: Some(stored.clone()) });
    }
    let Some(result) = value.get("operationResult").filter(|result| result.get("status").is_some()) else {
        return Err(ToolError::new("ENGINE_UNAVAILABLE", "The engine operation answered out of shape"));
    };
    let images = value
        .get("images")
        .and_then(Value::as_array)
        .map(|images| {
            images
                .iter()
                .filter_map(|image| Some(ToolImage { data: image.get("data")?.as_str()?.to_owned(), mime_type: image.get("mimeType")?.as_str()?.to_owned() }))
                .collect()
        })
        .unwrap_or_default();
    Ok(OperationAnswer { result: result.clone(), images, compact: value.get("compact").and_then(Value::as_bool), tool_result: None })
}

/// The MCP server of HOI4 Agent Tools over an engine registry.
pub struct ToolService<'a> {
    surface: &'a Surface,
    registry: Arc<Registry>,
    workspaces: &'a Workspaces,
    profiles: Vec<&'static str>,
    /// The workspaces whose interrupted rewrites were looked for.
    recovered: Mutex<BTreeSet<String>>,
}

/// The folders the client has open, asked for when a call names no workspace.
pub trait ClientRoots {
    fn paths(&self) -> Result<Vec<std::path::PathBuf>, ToolError>;
}

/// Around one call: who calls, what its operation may use, and the client's folders when the
/// client offers them.
pub struct Call<'c> {
    pub caller: &'c CallerContext,
    pub context: &'c OpContext,
    pub roots: Option<&'c dyn ClientRoots>,
}

/// The arguments of a call after the lenient forms and the schema of its tool.
pub enum CheckedArguments {
    Accepted(Value),
    /// The `INVALID_ARGUMENTS` tool answer.
    Refused(Value),
    /// A check threw: the request fails with this message.
    Thrown(String),
}

impl<'a> ToolService<'a> {
    pub fn new(surface: &'a Surface, registry: Arc<Registry>, workspaces: &'a Workspaces) -> Self {
        let profiles = resolve_profiles(workspaces.configuration().profiles.as_deref());
        Self { surface, registry, workspaces, profiles, recovered: Mutex::new(BTreeSet::new()) }
    }

    pub fn surface(&self) -> &'a Surface {
        self.surface
    }

    pub fn workspaces(&self) -> &'a Workspaces {
        self.workspaces
    }

    /// What an operation of this server may use: the other operations and the cancel flag.
    pub fn context(&self, cancelled: Option<Arc<std::sync::atomic::AtomicBool>>) -> OpContext {
        let dispatcher: Arc<dyn OpDispatch> = Arc::clone(&self.registry) as Arc<dyn OpDispatch>;
        OpContext::new(Some(dispatcher), cancelled)
    }

    pub fn instructions(&self) -> String {
        format!("{}{}", self.surface.base_instructions, profile_instructions(&self.profiles))
    }

    /// The tools this session lists.
    pub fn listed_tools(&self) -> Vec<Value> {
        self.surface
            .tools
            .iter()
            .filter(|tool| tool.get("name").and_then(Value::as_str).is_some_and(|name| profiles_of(name).iter().any(|profile| self.profiles.contains(profile))))
            .cloned()
            .collect()
    }

    pub(crate) fn initialize(&self, params: &Map<String, Value>) -> Value {
        json!({
            "protocolVersion": negotiate(params.get("protocolVersion").and_then(Value::as_str)),
            "capabilities": self.surface.capabilities,
            "serverInfo": self.surface.server_info,
            "instructions": self.instructions(),
        })
    }

    fn workspace_for(&self, name: &str, arguments: &Value, call: &Call<'_>) -> Result<Option<String>, ToolError> {
        let principal = call.caller.principal.as_deref();
        let resolver = self.workspaces.get();
        // `resolveCurrentWorkspaceId` of `create.ts`: the client's roots, else the working folder.
        let current = || match call.roots {
            Some(roots) => resolver.resolve_client_workspace_id(&roots.paths()?, principal),
            None => resolver.resolve_current_workspace_id(principal),
        };
        let requested = arguments.get("workspaceId").and_then(Value::as_str).unwrap_or(CURRENT_WORKSPACE_ID);
        let documentation = DOCUMENTATION_TOOLS.contains(&name);
        if documentation && requested == DOCS_WORKSPACE_ID {
            return Ok(None);
        }
        let relative = if SOURCE_RESOLVING_TOOLS.contains(&name) {
            arguments.get("relativePath").and_then(Value::as_str)
        } else if name == "hoi4.script_validate" {
            arguments.get("path").and_then(Value::as_str)
        } else {
            None
        };
        let resolved = if relative.is_some() || name == "hoi4.script_validate" || name.starts_with("hoi4.reference_") || name == "hoi4.skill" {
            resolver.resolve_for_source(requested, relative, principal, &current)
        } else if requested == CURRENT_WORKSPACE_ID {
            current()
        } else {
            resolver.resolve_workspace_id(requested, principal)
        };
        match resolved {
            Ok(id) => Ok(Some(id)),
            Err(failure)
                if documentation
                    && requested == CURRENT_WORKSPACE_ID
                    && matches!(failure.code.as_str(), "WORKSPACE_CONTEXT_NOT_FOUND" | "WORKSPACE_CONTEXT_REQUIRED") =>
            {
                let configuration = resolver.configuration();
                if configuration.game_root.is_none() && configuration.docs_root.is_none() {
                    return Err(ToolError::with_details(&failure.code, format!("{}. {FETCH_DOCS_FIX}", failure.message), failure.details));
                }
                Ok(None)
            }
            Err(failure) => Err(failure),
        }
    }

    /// The answer of `McpServer` for a tool nobody registered.
    pub(crate) fn unknown_tool(name: &str) -> Value {
        json!({ "content": [{ "type": "text", "text": format!("MCP error {INVALID_PARAMS}: Tool {name} not found") }], "isError": true })
    }

    /// Checks the arguments of a tool the surface lists.
    pub fn check_arguments(&self, name: &str, arguments: Option<&Value>) -> CheckedArguments {
        let surface = self.surface;
        let arguments = normalize_tool_arguments(name, arguments.unwrap_or(&json!({})));
        match surface.validator.parse(name, &arguments) {
            Some(Ok(parsed)) => CheckedArguments::Accepted(parsed),
            Some(Err(mut issues)) => match issues.first() {
                Some(issue) if issue.code == THROWN => CheckedArguments::Thrown(issues.swap_remove(0).message),
                _ => {
                    let workspace = arguments.get("workspaceId").and_then(Value::as_str).unwrap_or(CURRENT_WORKSPACE_ID);
                    CheckedArguments::Refused(error_result(&invalid_arguments_error(name, &issues, &surface.validator, &surface.examples), workspace))
                }
            },
            None => CheckedArguments::Accepted(arguments),
        }
    }

    /// The workspace as an operation reads it: the resolved one, the scan limits, the package
    /// version for provenance, and, for a tool that writes, the binding of the rewrite journal.
    fn operation_workspace(&self, workspace: &ResolvedWorkspace, writes: bool, principal: Option<&str>) -> ToolWorkspace {
        let resolver = self.workspaces.get();
        let raw = &resolver.configuration().raw;
        let mut out = workspace.to_tool_workspace();
        out.extra.insert(
            "scanLimits".to_owned(),
            json!({ "maxFiles": raw["scanMaxFiles"], "maxBytes": raw["scanMaxBytes"], "maxFileBytes": raw["scanMaxFileBytes"] }),
        );
        let artifact_limits =
            json!({ "maxBytes": raw["artifactMaxBytes"], "maxEntries": raw["artifactMaxEntries"], "maxSingleBytes": raw["artifactMaxSingleBytes"] });
        out.extra.insert("artifactLimits".to_owned(), artifact_limits);
        out.extra.insert("toolVersion".to_owned(), self.surface.server_info["version"].clone());
        if let Some(principal) = principal {
            out.extra.insert("principal".to_owned(), json!(principal));
        }
        if writes && let (Some(state), Some(key)) = (resolver.server_state_root(), resolver.journal_key()) {
            // `transactionRootFingerprint`.
            out.extra.insert("rootFingerprint".to_owned(), json!(workspace.workspace_identity));
            out.extra.insert("serverStateRoot".to_owned(), json!(state.to_string_lossy()));
            out.extra.insert("journalKey".to_owned(), json!(key));
        }
        out
    }

    /// `CoreEngine.ensureRecovered`: an interrupted rewrite of a workspace is repaired before its
    /// first use. A failure goes to stderr and refuses rewrites only, which check again.
    fn recover_once(&self, workspace: &ResolvedWorkspace) {
        let resolver = self.workspaces.get();
        let (Some(state), Some(key)) = (resolver.server_state_root(), resolver.journal_key()) else { return };
        // Held during the recovery, so that a second call waits for it.
        let mut recovered = self.recovered.lock().unwrap_or_else(PoisonError::into_inner);
        if !recovered.insert(workspace.id.clone()) || !workspace.cache_root.join("transactions").is_dir() {
            return;
        }
        let request = json!({
            "workspaceId": workspace.id,
            "workspaceIdentity": workspace.workspace_identity,
            "rootFingerprint": workspace.workspace_identity,
            "serverStateRoot": state.to_string_lossy(),
            "journalKey": key,
            "modRoot": workspace.mod_root.to_string_lossy(),
            "cacheRoot": workspace.cache_root.to_string_lossy(),
            "artifactRoot": workspace.artifact_root.to_string_lossy(),
        });
        if let Some(OpResponse { result: Err(failure), .. }) = self.registry.dispatch("txn.recover", &OpContext::default(), &request, &[]) {
            eprintln!(
                "{}",
                json!({ "level": "error", "event": "transaction_recovery_blocked", "workspaceId": workspace.id, "code": failure["code"], "message": failure["message"] })
            );
        }
    }

    /// `tools/call` for a tool the surface lists: an answer with `isError` for every refusal. A
    /// check that throws while the arguments are validated (a GUI input budget) fails the request
    /// as Node's does: `Err` holds the JSON-RPC internal error message.
    pub fn call_tool(&self, name: &str, arguments: Option<&Value>, call: &Call<'_>) -> Result<Value, String> {
        let caller = call.caller;
        let surface = self.surface;
        if !surface.validator.has_tool(name) {
            return Ok(Self::unknown_tool(name));
        }
        let resolver = self.workspaces.get();
        if let Some(failure) = resolver.startup_error()
            && (surface.domain_tools.contains(name) || JOB_TOOLS.contains(&name))
        {
            return Ok(error_result(&failure, ""));
        }
        let mut parsed = match self.check_arguments(name, arguments) {
            CheckedArguments::Accepted(parsed) => parsed,
            CheckedArguments::Refused(answer) => return Ok(answer),
            CheckedArguments::Thrown(message) => return Err(message),
        };
        let requested = parsed.get("workspaceId").and_then(Value::as_str).unwrap_or(CURRENT_WORKSPACE_ID).to_owned();
        if caller.principal.is_some() {
            let scope = if surface.mutation_tools.contains(name) { "hoi4:write" } else { "hoi4:read" };
            if !caller.scopes.iter().any(|granted| granted == scope) {
                let mut details = Map::new();
                details.insert("requiredScope".to_owned(), json!(scope));
                return Ok(error_result(
                    &ToolError::with_details("AUTH_SCOPE_REQUIRED", format!("This operation requires the {scope} scope"), details),
                    &requested,
                ));
            }
        }
        let workspace = match self.workspace_for(name, &parsed, call) {
            Ok(Some(id)) => match resolver.get(&id, caller.principal.as_deref()) {
                Ok(workspace) => {
                    self.recover_once(workspace);
                    Some(self.operation_workspace(workspace, surface.mutation_tools.contains(name), caller.principal.as_deref()))
                }
                Err(failure) => return Ok(error_result(&failure, &requested)),
            },
            Ok(None) => None,
            Err(failure) => return Ok(error_result(&failure, &requested)),
        };
        let workspace_id = workspace.as_ref().map_or_else(
            || if DOCUMENTATION_TOOLS.contains(&name) { DOCS_WORKSPACE_ID.to_owned() } else { requested.clone() },
            |workspace| workspace.id.clone(),
        );
        if let Some(workspace) = &workspace
            && surface.domain_tools.contains(name)
        {
            // `OperationTaskService.submit`: an operation sees the workspace the name stood for.
            parsed["workspaceId"] = json!(workspace.id);
        }
        let operation = tool_op_name(name);
        let mut request = json!({ "arguments": parsed, "configuration": self.workspaces.get().configuration().to_value() });
        if let Some(workspace) = &workspace {
            request["workspace"] = serde_json::to_value(workspace).unwrap_or(Value::Null);
        }
        if let Some(principal) = &caller.principal {
            request["principal"] = json!(principal);
            request["scopes"] = json!(caller.scopes);
        }
        if let Some(state) = self.workspaces.get().server_state_root() {
            request["serverStateRoot"] = json!(state.to_string_lossy());
        }
        let Some(response) = self.registry.dispatch(&operation, call.context, &request, &[]) else {
            let mut details = Map::new();
            details.insert("operation".to_owned(), json!(operation));
            return Ok(error_result(&ToolError::with_details("ENGINE_UNAVAILABLE", format!("The engine does not answer {name} yet"), details), &workspace_id));
        };
        match response.result.map_err(|value| ToolError::from_value(&value)).and_then(read_answer) {
            Ok(OperationAnswer { tool_result: Some(stored), .. }) => Ok(stored),
            Ok(answer) => {
                let compact = answer.compact.unwrap_or(DOCUMENTATION_TOOLS.contains(&name) || name == "hoi4.skill");
                Ok(tool_result(&answer.result, &answer.images, compact))
            }
            Err(failure) => Ok(error_result(&failure, &workspace_id)),
        }
    }

    pub(crate) fn get_prompt(&self, params: &Map<String, Value>) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        if name != "hoi4.probability_analysis" {
            return Err((INVALID_PARAMS, format!("Prompt {name} not found")));
        }
        let arguments = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
        let objective = arguments.get("objective").and_then(Value::as_str).filter(|text| !text.is_empty() && text.encode_utf16().count() <= 4096);
        let hint = arguments.get("sourceHint");
        let hint_valid = hint.is_none_or(|hint| hint.as_str().is_some_and(|text| text.encode_utf16().count() <= 1024));
        let (Some(objective), true) = (objective, hint_valid) else {
            return Err((INVALID_PARAMS, format!("Invalid arguments for prompt {name}")));
        };
        let hint = hint.and_then(Value::as_str).map(|hint| format!("\nSource hint: {hint}")).unwrap_or_default();
        Ok(json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": format!(
            "Analyze this HOI4 weighted-logic task: {objective}{hint}\nIdentify the exact weighted surface and adapter, declare representative world-state scenarios and every required candidate or external factor, inspect first, run the narrowest useful evaluate/sweep/simulate/sequence/compare operation, review linked uncertainty and provenance, then return the findings to the normal owning modding workflow. Do not infer missing state, execute effects, or edit source through probability tools."
        ) } }] }))
    }

    /// `resources/read` of a stored artifact.
    pub(crate) fn read_resource(&self, params: &Map<String, Value>, caller: &CallerContext) -> Result<Value, ToolError> {
        let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default();
        read_artifact(uri, self.workspaces.get(), caller.principal.as_deref(), &self.registry)
    }
}

impl McpService for ToolService<'_> {
    fn handle(&self, message: &Value, caller: &CallerContext) -> Option<Value> {
        if classify(message) != Some(MessageKind::Request) {
            return None;
        }
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
        let empty = Map::new();
        let params = message.get("params").and_then(Value::as_object).unwrap_or(&empty);
        let result = match method {
            "initialize" => {
                if !params.get("protocolVersion").is_some_and(Value::is_string) {
                    return Some(error_response(id, INVALID_PARAMS, "Invalid initialize parameters"));
                }
                self.initialize(params)
            }
            "ping" | "logging/setLevel" => json!({}),
            "tools/list" => json!({ "tools": self.listed_tools() }),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(error_response(id, INVALID_PARAMS, "Invalid tools/call parameters"));
                };
                match self.call_tool(name, params.get("arguments"), &Call { caller, context: &self.context(None), roots: None }) {
                    Ok(answer) => answer,
                    Err(message) => return Some(error_response(id, INTERNAL_ERROR, &message)),
                }
            }
            "prompts/list" => json!({ "prompts": self.surface.prompts }),
            "prompts/get" => match self.get_prompt(params) {
                Ok(value) => value,
                Err((code, text)) => return Some(error_response(id, code, &text)),
            },
            "resources/list" => json!({ "resources": if caller.principal.is_none() { self.surface.resources.clone() } else { Vec::new() } }),
            "resources/templates/list" => json!({ "resourceTemplates": self.surface.resource_templates }),
            "resources/read" => match self.read_resource(params, caller) {
                Ok(value) => value,
                Err(failure) => return Some(error_response(id, INTERNAL_ERROR, &failure.message)),
            },
            _ => return Some(error_response(id, METHOD_NOT_FOUND, "Method not found")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_and_their_sentence_match_the_node_server() {
        let surface = Surface::embedded();
        assert_eq!(profile_instructions(&PROFILES), "");
        let core = resolve_profiles(Some(&["core".to_owned()]));
        let node: Value = serde_json::from_str(NODE_SURFACE).unwrap();
        for selection in ["core", "map", "advanced", "core,map", "core,advanced", "map,advanced", "all"] {
            let names: Vec<String> = selection.split(',').map(str::to_owned).collect();
            let profiles = resolve_profiles(Some(&names));
            let expected = node["initialize"]["instructions"][selection].as_str().unwrap();
            assert_eq!(format!("{}{}", surface.base_instructions, profile_instructions(&profiles)), expected, "{selection}");
        }
        assert_eq!(core, vec!["core"]);
        assert!(parse_profiles(Some("core, nope")).is_err());
        assert_eq!(parse_profiles(Some("  ")).unwrap(), None);
    }
}
