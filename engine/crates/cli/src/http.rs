//! `hoi4-engine http [--config FILE]`: the MCP server over Streamable HTTP.
//!
//! Ported from `src/bin/http.ts`. The npm command `hoi4-agent-tools-http` still starts the
//! TypeScript server: a session of this one has no TypeScript part, so a tool named in
//! `hoi4_server::node_part` answers `ENGINE_UNAVAILABLE` here, and a deployment with OAuth is
//! refused until a JWT verifier exists. The npm command changes when neither is left.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use hoi4_server::http::start_http_server;
use hoi4_server::server_record::{HEARTBEAT_MS, ServerRecord};
use hoi4_server::service::{Surface, ToolService};
use hoi4_server::shaping::ToolError;
use hoi4_server::workspace::{Resolver, Workspaces, configuration_path};
use serde_json::json;

use crate::mcp::{current_directory, environment, load_configuration, report, report_startup_failure, with_client_settings};

/// Serves until the process is stopped. Every workspace loads before the first connection, and a
/// configuration or workspace error stops the start.
pub fn run(arguments: &[String]) -> ExitCode {
    match serve(arguments) {
        Ok(never) => match never {},
        Err(failure) => {
            report_startup_failure(&failure);
            ExitCode::from(1)
        }
    }
}

fn serve(arguments: &[String]) -> Result<std::convert::Infallible, ToolError> {
    let current = current_directory();
    let configuration = configuration_path(arguments, &environment).and_then(|path| load_configuration(&path, &current))?;
    let configuration = with_client_settings(configuration).map_err(|message| ToolError::new("INTERNAL_ERROR", message))?;
    let http = configuration.http.clone();
    let state_root = configuration.server_state_root.clone();
    // One server for the life of the process; the transport threads borrow it.
    let workspaces: &'static Workspaces = Box::leak(Box::new(Workspaces::from(Resolver::create(configuration, &current)?)));
    let surface = Surface::embedded();
    let service = ToolService::new(surface, Arc::new(crate::registry::build_registry()), workspaces);
    let handle = start_http_server(http, &environment, None, Arc::new(service)).map_err(|failure| ToolError::new(failure.code, failure.message))?;
    report("info", "http_listening", json!({ "url": handle.url() }));
    let record = ServerRecord::new(surface.server_info["version"].clone(), "http", state_root.as_deref(), None, Arc::default());
    loop {
        record.beat();
        std::thread::sleep(Duration::from_millis(HEARTBEAT_MS));
    }
}
