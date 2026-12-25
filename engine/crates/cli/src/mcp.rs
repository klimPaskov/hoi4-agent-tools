//! `hoi4-engine mcp [--config FILE]`: the HOI4 Agent Tools MCP server over stdio.
//!
//! The npm package starts it (`src/bin/stdio.ts`), with the client's own pipes. It reads the same
//! configuration file and the same environment variables as the TypeScript server it replaces
//! (`src/hoi4_agent_tools/runtime.ts`, `createEngine` as the stdio entry calls it), so an update
//! asks nothing of a user. What is not in Rust yet is answered by the TypeScript part, named in
//! `hoi4_server::node_part`.
//!
//! The handshake and the tool list wait for no workspace (ADR 0092). A configuration error does
//! not stop the server: it goes to stderr as a `startup_failed` event and is the answer of the
//! first call that needs a workspace. Nothing but MCP messages goes to stdout. The exit code is
//! never 2, which the launcher reads as "this engine has no `mcp` command".

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hoi4_core::canonical::canonical_json;
use hoi4_server::front::{Front, serve};
use hoi4_server::node_part::{NODE_PART_ENV, NodeCommand, NodePart};
use hoi4_server::server_record::{HEARTBEAT_MS, ServerRecord, now_ms};
use hoi4_server::service::{PROFILES_ENV, Surface, ToolService, parse_profiles};
use hoi4_server::shaping::ToolError;
use hoi4_server::stdio::{Output, PARENT_POLL_MS, StdioExitReason, StdioLifetime, error_text};
use hoi4_server::workspace::{
    Configuration, Resolver, Workspaces, automatic_configuration, configuration_path, default_configuration_path, default_docs_root, with_working_folder_mod,
};
use serde_json::{Value, json};

/// Set by the launcher: the process ids, comma separated, whose end means that no client is left.
const PARENTS_ENV: &str = "HOI4_AGENT_TOOLS_PARENTS";
const IDLE_EXIT_ENV: &str = "HOI4_AGENT_STDIO_IDLE_EXIT_MINUTES";

pub(crate) fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

pub(crate) fn report(level: &str, event: &str, fields: Value) {
    let mut line = json!({ "level": level, "event": event });
    if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), fields) {
        line.extend(fields);
    }
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{}", canonical_json(&line));
}

pub(crate) fn report_startup_failure(failure: &ToolError) {
    report("error", "startup_failed", json!({ "code": failure.code, "message": failure.message }));
}

/// `loadStartupConfiguration`: the file, or the automatic configuration when the default file
/// does not exist and no path was chosen.
pub(crate) fn load_configuration(path: &Path, current: &Path) -> Result<Configuration, ToolError> {
    let failure = match Configuration::load(path) {
        Ok(configuration) => return Ok(configuration),
        Err(failure) => failure,
    };
    let automatic = failure.code == "CONFIG_READ_FAILED"
        && path == default_configuration_path(&environment)
        && environment("HOI4_AGENT_CONFIG").is_none()
        && !path.is_file();
    if automatic { Ok(automatic_configuration(current, &environment)) } else { Err(failure) }
}

pub(crate) fn current_directory() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// The profiles the client chose, and the folder of the fetched docs pack.
pub(crate) fn with_client_settings(mut configuration: Configuration) -> Result<Configuration, String> {
    if let Some(profiles) = parse_profiles(environment(PROFILES_ENV).as_deref())? {
        configuration.profiles = Some(profiles);
    }
    if configuration.docs_root.is_none() {
        configuration.docs_root = Some(default_docs_root(&environment).to_string_lossy().into_owned());
    }
    Ok(configuration)
}

/// `idleExitMinutes`: the client's own limit, or the configured one.
fn idle_exit_minutes(configuration: &Configuration) -> Result<u64, String> {
    match environment(IDLE_EXIT_ENV).filter(|text| !text.trim().is_empty()) {
        None => Ok(configuration.raw.get("stdioIdleExitMinutes").and_then(Value::as_u64).unwrap_or(0)),
        Some(text) => text
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|minutes| *minutes <= 10_080)
            .ok_or_else(|| format!("{IDLE_EXIT_ENV} must be a whole number from 0 to 10080")),
    }
}

/// The processes to watch: those the launcher names, else the parent where the system tells it.
fn parents() -> Vec<u32> {
    if let Some(text) = environment(PARENTS_ENV) {
        return text.split(',').filter_map(|pid| pid.trim().parse().ok()).filter(|pid| *pid > 1).collect();
    }
    #[cfg(unix)]
    {
        vec![std::os::unix::process::parent_id()]
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

/// Keeps the record of this server, polls the lifetime rules and ends the process when no client
/// can reach it.
fn watch(lifetime: &Mutex<StdioLifetime>, output: &Output, record: &ServerRecord) {
    let mut beaten = 0;
    loop {
        if now_ms().saturating_sub(beaten) >= HEARTBEAT_MS {
            beaten = now_ms();
            record.beat();
        }
        std::thread::sleep(Duration::from_millis(PARENT_POLL_MS));
        if output.failed() {
            report("error", "transport_error", json!({ "code": "STDIO_PROTOCOL_ERROR", "message": error_text("STDIO_OUTPUT_FAILED") }));
            record.remove();
            std::process::exit(1);
        }
        let reason = lifetime.lock().unwrap_or_else(PoisonError::into_inner).check(now_ms());
        if let Some(reason) = reason {
            let reason = match reason {
                StdioExitReason::ParentExited => "parent_exited",
                StdioExitReason::Idle => "idle",
            };
            report("info", "stdio_exit", json!({ "reason": reason }));
            // The TypeScript part sees its input close and ends by itself.
            record.remove();
            std::process::exit(0);
        }
    }
}

/// Loads the workspaces when the first call needs them.
fn load_workspaces(configuration: &Configuration, current: &Path) -> Resolver {
    Resolver::create(configuration.clone(), current).unwrap_or_else(|failure| {
        report_startup_failure(&failure);
        Resolver::failed(configuration.clone(), failure, current)
    })
}

/// Serves one client. `arguments` are those after `mcp`.
pub fn run(arguments: &[String]) -> ExitCode {
    let current = current_directory();
    let mut startup_failure: Option<ToolError> = None;
    let configuration = configuration_path(arguments, &environment).and_then(|path| load_configuration(&path, &current)).unwrap_or_else(|failure| {
        startup_failure = Some(failure);
        Configuration::empty()
    });
    let settings = idle_exit_minutes(&configuration).and_then(|minutes| Ok((with_client_settings(configuration)?, minutes)));
    let (mut configuration, idle_minutes) = match settings {
        Ok(settings) => settings,
        Err(message) => {
            report("error", "startup_failed", json!({ "code": "INTERNAL_ERROR", "message": message }));
            return ExitCode::from(1);
        }
    };
    configuration.profiles.get_or_insert_with(|| vec!["core".to_owned()]);
    let command = NodeCommand::locate(environment(NODE_PART_ENV).as_deref(), std::env::current_exe().ok().as_deref(), arguments);
    if let Some(command) = &command
        && configuration.raw.get("plugins").and_then(Value::as_array).is_some_and(|plugins| !plugins.is_empty())
    {
        return match command.serve_instead() {
            Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            Err(failure) => {
                report("error", "startup_failed", json!({ "code": "INTERNAL_ERROR", "message": failure.to_string() }));
                ExitCode::from(1)
            }
        };
    }
    let workspaces = match startup_failure {
        Some(failure) => {
            report_startup_failure(&failure);
            Workspaces::from(Resolver::failed(configuration, failure, &current))
        }
        None => {
            let configuration =
                with_working_folder_mod(configuration, &current, &environment, &mut |event, message| report("warn", event, json!({ "message": message })));
            let loaded = configuration.clone();
            let folder = current.clone();
            Workspaces::new(configuration, move || load_workspaces(&loaded, &folder))
        }
    };

    let parents = parents();
    let alive = {
        let parents = parents.clone();
        move |_: u32| parents.iter().all(|pid| hoi4_os::process_state(*pid).maybe_alive())
    };
    let lifetime = Arc::new(Mutex::new(StdioLifetime::new(parents.first().copied().unwrap_or(0), Box::new(alive), idle_minutes, PARENT_POLL_MS, now_ms())));
    let output = Output::new(Box::new(std::io::stdout()), Some(Arc::clone(&lifetime)));
    let node = NodePart::new(command, Arc::clone(&output));
    let surface = Surface::embedded();
    let state_root = workspaces.configuration().server_state_root.as_deref();
    let record = Arc::new(ServerRecord::new(surface.server_info["version"].clone(), "stdio", state_root, Some(Arc::clone(&lifetime)), node.pid()));
    {
        let (lifetime, output, record) = (Arc::clone(&lifetime), Arc::clone(&output), Arc::clone(&record));
        std::thread::spawn(move || {
            watch(&lifetime, &output, &record);
        });
    }

    let service = ToolService::new(surface, Arc::new(crate::registry::build_registry()), &workspaces);
    let front = Front::new(service, node, output).with_record(Arc::clone(&record));
    let exit = serve(BufReader::with_capacity(1 << 16, std::io::stdin()), &front, Some(&lifetime), &mut |code| {
        report("error", "transport_error", json!({ "code": code, "message": error_text(code) }));
    });
    record.remove();
    if exit.code().is_some() { ExitCode::from(1) } else { ExitCode::SUCCESS }
}

#[cfg(test)]
mod tests {
    use hoi4_core::tool::tool_op_name;
    use hoi4_server::node_part::NODE_PART_TOOLS;
    use hoi4_server::service::Surface;

    #[test]
    fn every_tool_is_answered_by_the_typescript_part_or_by_an_operation() {
        let registry = crate::registry::build_registry();
        let tools: Vec<&String> = Surface::embedded().validator.tool_names().collect();
        for tool in &tools {
            assert!(
                NODE_PART_TOOLS.contains(&tool.as_str()) || registry.contains(&tool_op_name(tool)),
                "{tool} left NODE_PART_TOOLS without a {} operation",
                tool_op_name(tool)
            );
        }
        for named in NODE_PART_TOOLS {
            assert!(tools.iter().any(|tool| tool.as_str() == named), "{named} is no tool");
        }
        assert!(NODE_PART_TOOLS.is_sorted());
    }
}
