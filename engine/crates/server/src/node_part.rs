//! The part of the server that still runs in TypeScript, and the one place that names it.
//!
//! While the port is not finished, the Rust server answers what it can itself and passes the rest
//! to the TypeScript server, a child process that speaks the same MCP over its stdin and stdout.
//! The child starts with the first message that needs it. What it writes goes to the client
//! unchanged, so its answers, progress and requests to the client (`roots/list`) are its own.
//!
//! A tool leaves [`NODE_PART_TOOLS`] in the commit that proves its `tool.<name>` operation equal.
//! When the list is empty and the methods of [`crate::front`] that forward are ported, this file,
//! `src/bin/node-part.ts` and the TypeScript server are deleted together.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use crate::jsonrpc::{INTERNAL_ERROR, MessageKind, classify, error_response};
use crate::stdio::Output;

/// The tools the TypeScript part answers.
pub const NODE_PART_TOOLS: [&str; 48] = [
    "hoi4.asset_inspect",
    "hoi4.character_write",
    "hoi4.common_write",
    "hoi4.compat_check",
    "hoi4.country_write",
    "hoi4.decision_inspect",
    "hoi4.decision_write",
    "hoi4.doctrine_write",
    "hoi4.error_log",
    "hoi4.event_inspect",
    "hoi4.event_render",
    "hoi4.event_write",
    "hoi4.explain_error",
    "hoi4.focus_inspect",
    "hoi4.focus_render",
    "hoi4.focus_rewrite",
    "hoi4.gui_inspect",
    "hoi4.gui_render",
    "hoi4.gui_rewrite",
    "hoi4.idea_inspect",
    "hoi4.idea_write",
    "hoi4.impact_inspect",
    "hoi4.job_cancel",
    "hoi4.job_inspect",
    "hoi4.localisation_inspect",
    "hoi4.localisation_write",
    "hoi4.map_inspect",
    "hoi4.map_rewrite",
    "hoi4.mechanic_test",
    "hoi4.mod_health",
    "hoi4.mod_index",
    "hoi4.oob_write",
    "hoi4.package_check",
    "hoi4.probability_analyze",
    "hoi4.probability_inspect",
    "hoi4.reference_context",
    "hoi4.reference_read",
    "hoi4.reference_search",
    "hoi4.scenario_test",
    "hoi4.script_guard",
    "hoi4.script_validate",
    "hoi4.skill",
    "hoi4.source_lookup",
    "hoi4.system_inspect",
    "hoi4.tech_inspect",
    "hoi4.tech_render",
    "hoi4.tech_write",
    "hoi4.unit_inspect",
];

/// Set by `dist/bin/stdio.js`: a JSON array with the program and arguments that start the part.
pub const NODE_PART_ENV: &str = "HOI4_AGENT_TOOLS_NODE_PART";
/// The id of the handshake this file replays to a new child. Its answer never reaches the client.
const REPLAY_ID: &str = "hoi4-agent-tools:handshake";

/// How to start the TypeScript part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCommand {
    pub program: String,
    pub arguments: Vec<String>,
}

impl NodeCommand {
    /// The command of [`NODE_PART_ENV`], or `node dist/bin/node-part.js` of the package that
    /// holds this program under `engine/bin/<platform>/`. `arguments` are the server's own.
    pub fn locate(environment: Option<&str>, program: Option<&Path>, arguments: &[String]) -> Option<Self> {
        let mut words: Vec<String> = match environment.filter(|text| !text.is_empty()) {
            Some(text) => serde_json::from_str(text).ok()?,
            None => {
                let entry: PathBuf = program?.ancestors().nth(4)?.join("dist").join("bin").join("node-part.js");
                if !entry.is_file() {
                    return None;
                }
                vec!["node".to_owned(), entry.to_string_lossy().into_owned()]
            }
        };
        if words.is_empty() {
            return None;
        }
        let program = words.remove(0);
        words.extend(arguments.iter().cloned());
        Some(Self { program, arguments: words })
    }

    /// Gives the whole session to the TypeScript server and returns its exit code. A
    /// configuration with plugins needs it: a plugin is a TypeScript module that adds tools.
    pub fn serve_instead(&self) -> std::io::Result<i32> {
        Ok(self.command().status()?.code().unwrap_or(1))
    }

    /// The part beside this server, for the messages it is passed.
    fn piped(&self) -> Command {
        let mut command = self.command();
        // This process ends an idle session and keeps the server record; the part only follows it.
        command.env("HOI4_AGENT_STDIO_IDLE_EXIT_MINUTES", "0").env("HOI4_AGENT_TOOLS_BEHIND", "1").stdin(Stdio::piped()).stdout(Stdio::piped());
        command
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.arguments).env_remove(NODE_PART_ENV);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }
}

/// The requests a child still owes an answer, by the text of their id.
type Open = Arc<Mutex<BTreeMap<String, Value>>>;

struct Running {
    child: Child,
    input: ChildStdin,
    open: Open,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    /// The client's `initialize` parameters, replayed to a child that starts later.
    handshake: Option<Value>,
    initialized: bool,
    closed: bool,
}

/// The TypeScript part of one client session.
pub struct NodePart {
    command: Option<NodeCommand>,
    /// Its process id for the server record, 0 while it does not run.
    pid: Arc<AtomicU32>,
    output: Arc<Output>,
    state: Mutex<State>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_line(input: &mut ChildStdin, message: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    line.push(b'\n');
    input.write_all(&line)?;
    input.flush()
}

/// Copies the child's messages to the client until its output ends, then answers what it still owed.
fn relay(child_output: impl std::io::Read, output: &Output, open: &Open) {
    let mut reader = BufReader::with_capacity(1 << 16, child_output);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Plugins and libraries of the part may print; only JSON-RPC belongs on the client's pipe.
        let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
        if classify(&message) == Some(MessageKind::Response)
            && let Some(id) = message.get("id")
        {
            if id.as_str() == Some(REPLAY_ID) {
                continue;
            }
            lock(open).remove(&id.to_string());
        }
        output.send_line(&line, &message);
    }
    let owed: Vec<Value> = std::mem::take(&mut *lock(open)).into_values().collect();
    for id in owed {
        output.send(&error_response(id, INTERNAL_ERROR, "The TypeScript part of the server stopped before it answered; call again"));
    }
}

impl NodePart {
    pub fn new(command: Option<NodeCommand>, output: Arc<Output>) -> Self {
        Self { command, pid: Arc::default(), output, state: Mutex::new(State::default()) }
    }

    pub fn pid(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.pid)
    }

    /// Keeps the client's handshake for a child that starts later.
    pub fn remember_handshake(&self, params: &Value) {
        lock(&self.state).handshake = Some(params.clone());
    }

    /// The client's `notifications/initialized`.
    pub fn initialized(&self, message: &Value) {
        let mut state = lock(&self.state);
        state.initialized = true;
        if let Some(running) = state.running.as_mut() {
            let _ = write_line(&mut running.input, message);
        }
    }

    fn start(&self, state: &mut State) -> Result<(), String> {
        let Some(command) = &self.command else {
            return Err("The TypeScript part of the server was not found; reinstall hoi4-agent-tools".to_owned());
        };
        let mut child = command.piped().spawn().map_err(|error| format!("The TypeScript part of the server did not start: {error}"))?;
        let (Some(input), Some(child_output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("The TypeScript part of the server has no pipes".to_owned());
        };
        self.pid.store(child.id(), Ordering::Release);
        let open: Open = Arc::default();
        let (output, owed) = (Arc::clone(&self.output), Arc::clone(&open));
        std::thread::spawn(move || relay(child_output, &output, &owed));
        let mut running = Running { child, input, open };
        if let Some(params) = &state.handshake {
            let _ = write_line(&mut running.input, &json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "method": "initialize", "params": params }));
            if state.initialized {
                let _ = write_line(&mut running.input, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
            }
        }
        state.running = Some(running);
        Ok(())
    }

    /// Passes a message to the part and starts it when needed. A request the part cannot take is
    /// answered with an error.
    pub fn forward(&self, message: &Value) {
        let mut state = lock(&self.state);
        if state.closed {
            return;
        }
        let ended = state.running.as_mut().is_some_and(|running| !matches!(running.child.try_wait(), Ok(None)));
        if ended {
            self.pid.store(0, Ordering::Release);
            state.running = None;
        }
        let request = (classify(message) == Some(MessageKind::Request)).then(|| message.get("id").cloned()).flatten();
        if state.running.is_none()
            && let Err(failure) = self.start(&mut state)
        {
            if let Some(id) = request {
                self.output.send(&error_response(id, INTERNAL_ERROR, &failure));
            }
            return;
        }
        let Some(running) = state.running.as_mut() else { return };
        if let Some(id) = &request {
            lock(&running.open).insert(id.to_string(), id.clone());
        }
        if write_line(&mut running.input, message).is_err()
            && let Some(id) = request
            && lock(&running.open).remove(&id.to_string()).is_some()
        {
            self.output.send(&error_response(id, INTERNAL_ERROR, "The TypeScript part of the server stopped before it answered; call again"));
        }
    }

    /// Passes a notification or an answer of the client on, when the part runs.
    pub fn forward_if_running(&self, message: &Value) {
        if let Some(running) = lock(&self.state).running.as_mut() {
            if let Some(cancelled) = crate::stdio::cancelled_request(message) {
                // A cancelled request gets no answer, so none is owed.
                lock(&running.open).remove(&cancelled.to_string());
            }
            let _ = write_line(&mut running.input, message);
        }
    }

    /// Closes the part's input, as the client closed ours, and waits until it has ended.
    pub fn close(&self) {
        let running = {
            let mut state = lock(&self.state);
            state.closed = true;
            state.running.take()
        };
        if let Some(Running { mut child, input, .. }) = running {
            drop(input);
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_comes_from_the_launcher_or_the_package_layout() {
        let given = NodeCommand::locate(Some(r#"["node","--import","tsx","part.ts"]"#), None, &["--config".to_owned(), "a.json".to_owned()]).unwrap();
        assert_eq!(given.program, "node");
        assert_eq!(given.arguments, ["--import", "tsx", "part.ts", "--config", "a.json"]);
        assert_eq!(NodeCommand::locate(Some("[]"), None, &[]), None);
        assert_eq!(NodeCommand::locate(None, Some(Path::new("/nowhere/engine/bin/linux-x64/hoi4-engine")), &[]), None);
    }

    #[test]
    fn a_missing_part_answers_the_request_with_an_error() {
        let (output, written) = Output::recording();
        let part = NodePart::new(None, output);
        part.forward(&json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {} }));
        let answers = written.messages();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], 7);
        assert_eq!(answers[0]["error"]["code"], INTERNAL_ERROR);
    }

    #[test]
    fn the_replayed_handshake_and_noise_never_reach_the_client() {
        let (output, written) = Output::recording();
        let open: Open = Arc::default();
        lock(&open).insert("3".to_owned(), json!(3));
        lock(&open).insert("4".to_owned(), json!(4));
        let lines = format!(
            "{}\nplain text\n{}\n",
            json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": {} }),
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "ok": true } })
        );
        relay(lines.as_bytes(), &output, &open);
        let answers = written.messages();
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert_eq!(answers[0]["result"]["ok"], true);
        assert_eq!(answers[1]["id"], 4, "an unanswered request ends with an error");
        assert!(answers[1]["error"].is_object());
    }
}
