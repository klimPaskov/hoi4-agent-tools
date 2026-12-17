//! `hoi4-agent-tools`: the HOI4 Agent Tools MCP server over stdio, all in Rust.
//!
//! Ported from the stdio entry of the Node server (`createEngine` in
//! `src/hoi4_agent_tools/runtime.ts` with `workspaces: 'background'`, `defaultProfiles: ['core']`
//! and `workingFolderMod: true`), commit b55a8aad. It reads the same configuration file and the
//! same environment variables, and lists the same tools. A configuration or workspace error does
//! not stop the server: it is written to stderr as a `startup_failed` event and answered on the
//! first call that needs a workspace. Nothing but MCP messages goes to stdout.

#[path = "../registry.rs"]
mod registry;

use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use hoi4_core::canonical::canonical_json;
use hoi4_server::service::{PROFILES_ENV, Surface, ToolService, parse_profiles};
use hoi4_server::shaping::ToolError;
use hoi4_server::stdio::serve_stdio;
use hoi4_server::workspace::{Configuration, Resolver, automatic_configuration, configuration_path, default_configuration_path, default_docs_root, with_working_folder_mod};
use serde_json::json;

fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn report(level: &str, event: &str, fields: serde_json::Value) {
    let mut line = json!({ "level": level, "event": event });
    if let (Some(line), Some(fields)) = (line.as_object_mut(), fields.as_object()) {
        line.extend(fields.clone());
    }
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{}", canonical_json(&line));
}

fn report_startup_failure(failure: &ToolError) {
    report("error", "startup_failed", json!({ "code": failure.code, "message": failure.message }));
}

/// `loadStartupConfiguration`: the file, or the automatic configuration when the default file
/// does not exist and no path was chosen.
fn load_configuration(path: &std::path::Path, current: &std::path::Path) -> Result<Configuration, ToolError> {
    match Configuration::load(path) {
        Ok(configuration) => Ok(configuration),
        Err(failure) => {
            let automatic = failure.code == "CONFIG_READ_FAILED"
                && path == default_configuration_path(&environment)
                && environment("HOI4_AGENT_CONFIG").is_none()
                && !path.is_file();
            if automatic { Ok(automatic_configuration(current, &environment)) } else { Err(failure) }
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.iter().any(|argument| argument == "--version") {
        let surface = Surface::embedded();
        println!("{}", surface.server_info["version"].as_str().unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut startup_failure: Option<ToolError> = None;
    let mut configuration = match configuration_path(&arguments, &environment).and_then(|path| load_configuration(&path, &current)) {
        Ok(configuration) => configuration,
        Err(failure) => {
            startup_failure = Some(failure);
            Configuration::empty()
        }
    };
    let profiles = match parse_profiles(environment(PROFILES_ENV).as_deref()) {
        Ok(profiles) => profiles,
        Err(message) => {
            report("error", "startup_failed", json!({ "code": "INTERNAL_ERROR", "message": message }));
            return ExitCode::from(1);
        }
    };
    configuration.profiles = profiles.or(configuration.profiles.take()).or_else(|| Some(vec!["core".to_owned()]));
    if configuration.docs_root.is_none() {
        configuration.docs_root = Some(default_docs_root(&environment).to_string_lossy().into_owned());
    }
    if startup_failure.is_none() {
        configuration = with_working_folder_mod(configuration, &current, &environment, &mut |event, message| report("warn", event, json!({ "message": message })));
    }
    let resolver = match startup_failure {
        Some(failure) => {
            report_startup_failure(&failure);
            Resolver::failed(configuration, failure, &current)
        }
        None => match Resolver::create(configuration.clone(), &current) {
            Ok(resolver) => resolver,
            Err(failure) => {
                report_startup_failure(&failure);
                Resolver::failed(configuration, failure, &current)
            }
        },
    };
    let registry = registry::build_registry();
    let surface = Surface::embedded();
    let service = ToolService::new(surface, &registry, &resolver);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let exit = serve_stdio(BufReader::new(stdin.lock()), stdout.lock(), &service, None, &mut |code| report("warn", "stdio", json!({ "code": code })));
    if exit.code().is_some() { ExitCode::from(1) } else { ExitCode::SUCCESS }
}
