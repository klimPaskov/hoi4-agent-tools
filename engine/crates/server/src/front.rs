//! The stdio server of `hoi4-engine mcp`: what a client's message is answered by.
//!
//! Three things can answer: this thread, at once, for everything that only describes the server or
//! refuses a call; a thread of its own for a tool with a proven Rust operation, with progress and
//! cancellation; and the TypeScript part ([`crate::node_part`]) for the rest.
//!
//! Ported from `src/hoi4_agent_tools/mcp/transports/negotiated-stdio.ts` (the opening of a modern
//! session), `mcp/server/request-lifecycle.ts` (the order of the checks, the progress of a call)
//! and `core/request-scheduler.ts` (the execution slots).

use std::collections::BTreeMap;
use std::io::BufRead;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::Scope;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::jsonrpc::{CallerContext, INTERNAL_ERROR, METHOD_NOT_FOUND, MessageKind, classify, error_response};
use crate::node_part::{NODE_PART_TOOLS, NodePart};
use crate::progress::{PROGRESS_HEARTBEAT_INTERVAL, Progress};
use crate::server_record::{STATUS_URI, ServerRecord};
use crate::service::{Call, CheckedArguments, ClientRoots, ToolService};
use crate::shaping::{ToolError, error_result};
use crate::stdio::{Frame, FrameReader, Output, STDIO_MAX_FRAME_BYTES, StdioExit, StdioLifetime, cancelled_request};

/// The most calls that wait for a slot (`RequestScheduler.maxPending`).
const MAX_PENDING_CALLS: usize = 1024;
const LOG_LEVELS: [&str; 8] = ["debug", "info", "notice", "warning", "error", "critical", "alert", "emergency"];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The execution slots of one server process (`maxConcurrentTools`).
struct Slots {
    free: Mutex<usize>,
    changed: Condvar,
}

impl Slots {
    /// Waits for a slot; false when the call was cancelled first.
    fn take(&self, cancelled: &AtomicBool) -> bool {
        let mut free = lock(&self.free);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return false;
            }
            if *free > 0 {
                *free -= 1;
                return true;
            }
            free = self.changed.wait_timeout(free, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn give_back(&self) {
        *lock(&self.free) += 1;
        self.changed.notify_one();
    }
}

/// The start of the ids of this server's own requests to the client.
const ROOTS_ID: &str = "hoi4-agent-tools:roots:";
/// How long the client may take to answer one (the SDK's default).
const CLIENT_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// `roots/list`, asked by one running call.
struct AskedRoots<'c> {
    output: &'c Output,
    waiting: &'c Mutex<BTreeMap<String, Sender<Value>>>,
    asked: &'c AtomicU64,
    cancelled: &'c AtomicBool,
}

impl ClientRoots for AskedRoots<'_> {
    fn paths(&self) -> Result<Vec<PathBuf>, ToolError> {
        let id = format!("{ROOTS_ID}{}", self.asked.fetch_add(1, Ordering::Relaxed));
        let (answer, answered) = channel();
        lock(self.waiting).insert(id.clone(), answer);
        self.output.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "roots/list" }));
        let deadline = Instant::now() + CLIENT_ANSWER_TIMEOUT;
        let message = loop {
            match answered.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => break Some(message),
                Err(_) if self.cancelled.load(Ordering::Acquire) || Instant::now() > deadline => break None,
                Err(_) => {}
            }
        };
        lock(self.waiting).remove(&id);
        let message = message.ok_or_else(|| ToolError::new("INTERNAL_ERROR", "MCP error -32001: Request timed out"))?;
        let Some(roots) = message.get("result").and_then(|result| result.get("roots")).and_then(Value::as_array) else {
            let reason = message.get("error").and_then(|error| error.get("message")).and_then(Value::as_str).unwrap_or("The client did not list its roots");
            return Err(ToolError::new("INTERNAL_ERROR", reason));
        };
        Ok(roots.iter().filter_map(|root| url::Url::parse(root.get("uri")?.as_str()?).ok()?.to_file_path().ok()).collect())
    }
}

/// One client session.
pub struct Front<'a> {
    service: ToolService<'a>,
    node: NodePart,
    output: Arc<Output>,
    slots: Slots,
    /// The calls running here, by the text of their id, with their cancel flags.
    running: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    /// The client offers its folders, and the answers it still owes to `roots/list`.
    offers_roots: AtomicBool,
    waiting: Mutex<BTreeMap<String, Sender<Value>>>,
    asked: AtomicU64,
    /// The record of this process, for the status resource.
    record: Option<Arc<ServerRecord>>,
    /// Set by the first message: a session of the 2026 protocol belongs to the TypeScript part.
    modern: Mutex<Option<bool>>,
}

/// `isModernStdioOpening`.
fn is_modern_opening(message: &Value) -> bool {
    match message.get("method").and_then(Value::as_str) {
        None | Some("initialize") => false,
        Some("server/discover") => true,
        Some(_) => message
            .get("params")
            .and_then(|params| params.get("_meta"))
            .and_then(Value::as_object)
            .is_some_and(|meta| meta.keys().any(|key| key.starts_with("io.modelcontextprotocol/"))),
    }
}

/// The parameters `InitializeRequestSchema` accepts, as far as a client can get them wrong.
fn valid_initialize(params: &Map<String, Value>) -> bool {
    let client = params.get("clientInfo");
    let named = |key: &str| client.and_then(|client| client.get(key)).is_some_and(Value::is_string);
    params.get("protocolVersion").is_some_and(Value::is_string) && params.get("capabilities").is_some_and(Value::is_object) && named("name") && named("version")
}

impl<'a> Front<'a> {
    pub fn new(service: ToolService<'a>, node: NodePart, output: Arc<Output>) -> Self {
        let slots = service.workspaces().configuration().raw.get("maxConcurrentTools").and_then(Value::as_u64).unwrap_or(2).max(1);
        Self {
            service,
            node,
            output,
            slots: Slots { free: Mutex::new(usize::try_from(slots).unwrap_or(2)), changed: Condvar::new() },
            running: Mutex::new(BTreeMap::new()),
            offers_roots: AtomicBool::new(false),
            waiting: Mutex::new(BTreeMap::new()),
            asked: AtomicU64::new(1),
            record: None,
            modern: Mutex::new(None),
        }
    }

    /// Lists this server in the status resource.
    pub fn with_record(mut self, record: Arc<ServerRecord>) -> Self {
        self.record = Some(record);
        self
    }

    fn answer(&self, id: &Value, result: Value) {
        self.output.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    /// Takes one message of the client.
    pub fn receive<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>, message: Value) {
        let modern = *lock(&self.modern).get_or_insert_with(|| is_modern_opening(&message));
        if modern {
            self.node.forward(&message);
            return;
        }
        match classify(&message) {
            Some(MessageKind::Request) => self.request(scope, message),
            Some(MessageKind::Notification) if message.get("method").and_then(Value::as_str) == Some("notifications/initialized") => {
                self.node.initialized(&message)
            }
            Some(MessageKind::Notification) => {
                if let Some(id) = cancelled_request(&message)
                    && let Some(cancelled) = lock(&self.running).get(&id.to_string())
                {
                    cancelled.store(true, Ordering::Release);
                    return;
                }
                self.node.forward_if_running(&message);
            }
            _ => {
                if let Some(id) = message.get("id").and_then(Value::as_str)
                    && let Some(asking) = lock(&self.waiting).get(id)
                {
                    let _ = asking.send(message.clone());
                    return;
                }
                self.node.forward_if_running(&message);
            }
        }
    }

    fn request<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>, message: Value) {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let empty = Map::new();
        let params = message.get("params").and_then(Value::as_object).unwrap_or(&empty);
        let surface = self.service.surface();
        match message.get("method").and_then(Value::as_str).unwrap_or_default() {
            "initialize" if valid_initialize(params) => {
                self.node.remember_handshake(&message["params"]);
                self.offers_roots.store(params["capabilities"].get("roots").is_some_and(Value::is_object), Ordering::Release);
                self.answer(&id, self.service.initialize(params));
            }
            "ping" => self.answer(&id, json!({})),
            "logging/setLevel" if params.get("level").and_then(Value::as_str).is_some_and(|level| LOG_LEVELS.contains(&level)) => self.answer(&id, json!({})),
            "tools/list" => self.answer(&id, json!({ "tools": self.service.listed_tools() })),
            "prompts/list" => self.answer(&id, json!({ "prompts": surface.prompts })),
            "resources/templates/list" => self.answer(&id, json!({ "resourceTemplates": surface.resource_templates })),
            "prompts/get" => match self.service.get_prompt(params) {
                Ok(prompt) => self.answer(&id, prompt),
                Err(_) => self.node.forward(&message),
            },
            "tools/call" => self.call(scope, message),
            // Stored artifacts and the server status; the part answers other resources and refusals.
            "resources/read" => {
                scope.spawn(move || {
                    let params = message.get("params").and_then(Value::as_object).cloned().unwrap_or_default();
                    if let Some(record) = self.record.as_deref().filter(|_| params.get("uri").and_then(Value::as_str) == Some(STATUS_URI)) {
                        self.answer(&id, record.read(&self.service.workspaces().configuration().raw));
                        return;
                    }
                    match self.service.read_resource(&params, &CallerContext::default()) {
                        Ok(contents) => self.answer(&id, contents),
                        Err(_) => self.node.forward(&message),
                    }
                });
            }
            // Malformed forms of the methods above, resources and background tasks.
            "initialize" | "logging/setLevel" | "resources/list" | "tasks/get" | "tasks/result" | "tasks/list" | "tasks/cancel" => {
                self.node.forward(&message);
            }
            _ => self.output.send(&error_response(id, METHOD_NOT_FOUND, "Method not found")),
        }
    }

    /// `tools/call`.
    fn call<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>, message: Value) {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let arguments = params.get("arguments");
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        // A background task is a job of the TypeScript part.
        let plain = !name.is_empty() && params.get("task").is_none() && arguments.is_none_or(Value::is_object);
        if !plain {
            self.node.forward(&message);
            return;
        }
        if !self.service.surface().validator.has_tool(name) {
            self.answer(&id, ToolService::unknown_tool(name));
            return;
        }
        // A request key binds a call to a stored job, so that a repeated call returns its result.
        let keyed = arguments.is_some_and(|arguments| arguments.get("requestKey").is_some());
        if keyed || NODE_PART_TOOLS.contains(&name) {
            match self.service.check_arguments(name, arguments) {
                // The workspaces come first: when they cannot load, the call says so instead.
                CheckedArguments::Refused(answer) if self.service.workspaces().get().startup_error().is_none() => self.answer(&id, answer),
                _ => self.node.forward(&message),
            }
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut running = lock(&self.running);
            if running.len() >= MAX_PENDING_CALLS {
                let full = ToolError::new("REQUEST_QUEUE_FULL", "The server request queue is full; retry after current work completes");
                self.answer(&id, error_result(&full, ""));
                return;
            }
            running.insert(id.to_string(), Arc::clone(&cancelled));
        }
        scope.spawn(move || self.run(&id, &params, &cancelled));
    }

    /// Runs one call whose tool is answered in Rust.
    fn run(&self, id: &Value, params: &Value, cancelled: &Arc<AtomicBool>) {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        let progress = Progress::new(params, &self.output);
        let (finished, done) = std::sync::mpsc::channel::<()>();
        let outcome = std::thread::scope(|scope| {
            let progress = &progress;
            scope.spawn(move || progress.keep_alive(&done, PROGRESS_HEARTBEAT_INTERVAL));
            let outcome = self.slots.take(cancelled).then(|| {
                let context = self.service.context(Some(Arc::clone(cancelled)));
                let roots = AskedRoots { output: &self.output, waiting: &self.waiting, asked: &self.asked, cancelled };
                let caller = CallerContext::default();
                let offered = self.offers_roots.load(Ordering::Acquire).then_some(&roots as &dyn ClientRoots);
                let call = || self.service.call_tool(name, params.get("arguments"), &Call { caller: &caller, context: &context, roots: offered });
                let outcome = catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| Err("The server failed on this request".to_owned()));
                self.slots.give_back();
                outcome
            });
            drop(finished);
            outcome
        });
        lock(&self.running).remove(&id.to_string());
        // A cancelled request gets no answer.
        let Some(outcome) = outcome.filter(|_| !cancelled.load(Ordering::Acquire)) else { return };
        match outcome {
            Ok(result) => {
                if self.service.surface().domain_tools.contains(name) {
                    progress.report(2.0, 3.0, "Retrieving persistent operation result");
                    progress.report(3.0, 3.0, "Persistent operation complete");
                }
                self.answer(id, result);
            }
            Err(message) => self.output.send(&error_response(id.clone(), INTERNAL_ERROR, &message)),
        }
    }

    /// The client is gone: nothing more is written, running calls are cancelled, and the
    /// TypeScript part ends its own.
    fn close(&self) {
        self.output.close();
        for cancelled in lock(&self.running).values() {
            cancelled.store(true, Ordering::Release);
        }
        self.node.close();
    }
}

/// Serves the client until its input ends or a frame is refused, then waits for calls that still
/// run. `report` receives each stable error code; it must log to stderr only.
pub fn serve<R: BufRead>(input: R, front: &Front<'_>, lifetime: Option<&Mutex<StdioLifetime>>, report: &mut dyn FnMut(&'static str)) -> StdioExit {
    std::thread::scope(|scope| {
        let mut reader = FrameReader::new(input, STDIO_MAX_FRAME_BYTES);
        let exit = loop {
            match reader.next_frame() {
                Frame::Message(message) => {
                    if let Some(lifetime) = lifetime {
                        lock(lifetime).received(&message);
                    }
                    front.receive(scope, message);
                }
                Frame::Invalid => report("STDIO_INVALID_MESSAGE"),
                Frame::End(exit) => {
                    if let Some(code) = exit.code() {
                        report(code);
                    }
                    break exit;
                }
            }
        };
        front.close();
        exit
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Surface;
    use crate::stdio::Recording;
    use crate::workspace::{Configuration, Resolver, Workspaces};
    use hoi4_core::ops::{OpResponse, Registry};

    fn workspaces() -> Workspaces {
        let mut configuration = Configuration::empty();
        configuration.profiles = Some(vec!["all".to_owned()]);
        Workspaces::from(Resolver::create(configuration, &std::env::temp_dir()).unwrap())
    }

    /// Runs `messages` through a session without a TypeScript part.
    fn session(messages: &[Value]) -> (StdioExit, Recording) {
        let workspaces = workspaces();
        let (output, written) = Output::recording();
        let service = ToolService::new(Surface::embedded(), Arc::new(Registry::new()), &workspaces);
        let front = Front::new(service, NodePart::new(None, Arc::clone(&output)), output);
        let input: String = messages.iter().map(|message| format!("{message}\n")).collect();
        let exit = serve(input.as_bytes(), &front, None, &mut |_| {});
        (exit, written)
    }

    #[test]
    fn answers_the_descriptions_and_refusals_itself_and_asks_the_part_for_the_rest() {
        let (exit, written) = session(&[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "hoi4.nothing", "arguments": {} } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "hoi4.focus_inspect", "arguments": { "nope": 1 } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "hoi4.focus_inspect", "arguments": { "treeId": "x" } } }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "no/such" }),
        ]);
        assert_eq!(exit, StdioExit::EndOfInput);
        let answers = written.messages();
        assert_eq!(answers.len(), 6, "{answers:?}");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "hoi4-agent-tools");
        assert_eq!(answers[1]["result"]["tools"].as_array().map(Vec::len), Some(NODE_PART_TOOLS.len()));
        assert_eq!(answers[2]["result"]["content"][0]["text"], "MCP error -32602: Tool hoi4.nothing not found");
        assert_eq!(answers[3]["result"]["structuredContent"]["code"], "INVALID_ARGUMENTS");
        assert_eq!(answers[4]["error"]["code"], INTERNAL_ERROR, "there is no TypeScript part in this test");
        assert_eq!(answers[5]["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn a_modern_opening_belongs_to_the_typescript_part() {
        assert!(is_modern_opening(&json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover" })));
        assert!(is_modern_opening(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/clientInfo": {} } } })
        ));
        assert!(!is_modern_opening(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })));
        let (_, written) =
            session(&[json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover" }), json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" })]);
        assert!(written.messages().iter().all(|answer| answer["error"].is_object()), "both are the part's");
    }

    #[test]
    fn a_cancelled_call_gets_no_answer_and_waiting_calls_run_one_after_the_other() {
        let mut configuration = Configuration::from_value(&json!({ "version": 1, "maxConcurrentTools": 1 })).unwrap();
        configuration.docs_root = Some(std::env::temp_dir().to_string_lossy().into_owned());
        let workspaces = Workspaces::from(Resolver::create(configuration, &std::env::temp_dir()).unwrap());
        let mut registry = Registry::new();
        // Runs until it is cancelled, or answers at once for the query "quick".
        registry.add_fn("tool.reference_search", |context, request, _| {
            while request["arguments"]["query"] != "quick" && !context.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            OpResponse::error("STOPPED", "stopped")
        });
        let (output, written) = Output::recording();
        let service = ToolService::new(Surface::embedded(), Arc::new(registry), &workspaces);
        let front = Front::new(service, NodePart::new(None, Arc::clone(&output)), output);
        let start = |id: u64, query: &str| {
            let cancelled = Arc::new(AtomicBool::new(false));
            lock(&front.running).insert(id.to_string(), Arc::clone(&cancelled));
            (
                json!(id),
                json!({ "name": "hoi4.reference_search", "arguments": { "query": query, "workspaceId": "docs" }, "_meta": { "progressToken": id } }),
                cancelled,
            )
        };
        let (long, long_params, long_cancelled) = start(1, "slow");
        let (quick, quick_params, quick_cancelled) = start(2, "quick");
        std::thread::scope(|scope| {
            scope.spawn(|| front.run(&long, &long_params, &long_cancelled));
            while *lock(&front.slots.free) > 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            scope.spawn(|| front.run(&quick, &quick_params, &quick_cancelled));
            std::thread::sleep(Duration::from_millis(50));
            assert!(written.messages().iter().all(|message| message.get("id").is_none()), "the second call waits for the slot");
            front.receive(scope, json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } }));
        });
        let answers: Vec<Value> = written.messages().into_iter().filter(|message| message.get("id").is_some()).collect();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["id"], 2);
        assert_eq!(answers[0]["result"]["structuredContent"]["code"], "STOPPED");
    }

    #[test]
    fn a_call_without_a_workspace_asks_the_client_for_its_folders() {
        let scratch = std::env::temp_dir().join(format!("hoi4-front-roots-{}", std::process::id()));
        for name in ["first", "second"] {
            std::fs::create_dir_all(scratch.join(name)).unwrap();
        }
        let configuration = Configuration::from_value(&json!({
            "version": 1,
            "serverStateRoot": scratch.join("state"),
            "workspaces": [
                { "id": "first", "name": "First", "root": scratch.join("first") },
                { "id": "second", "name": "Second", "root": scratch.join("second") },
            ],
        }))
        .unwrap();
        let workspaces = Workspaces::from(Resolver::create(configuration, &std::env::temp_dir()).unwrap());
        let mut registry = Registry::new();
        registry.add_fn("tool.focus_inspect", |_, request, _| {
            assert_eq!(request["arguments"]["workspaceId"], "second", "the operation sees the resolved workspace");
            assert!(request["workspace"].get("journalKey").is_none(), "only a writer gets the journal key");
            assert_eq!(request["workspace"]["scanLimits"]["maxFiles"], 100_000);
            OpResponse::error("SEEN", request["workspace"]["id"].as_str().unwrap_or("none"))
        });
        registry.add_fn("tool.idea_write", |_, request, _| {
            let workspace = &request["workspace"];
            assert_eq!(workspace["rootFingerprint"], workspace["workspaceIdentity"]);
            assert_eq!(workspace["journalKey"].as_str().map(str::len), Some(64));
            OpResponse::error("SEEN", "bound")
        });
        let (output, written) = Output::recording();
        let service = ToolService::new(Surface::embedded(), Arc::new(registry), &workspaces);
        let front = Front::new(service, NodePart::new(None, Arc::clone(&output)), output);
        front.offers_roots.store(true, Ordering::Release);
        let params = json!({ "name": "hoi4.focus_inspect", "arguments": { "treeId": "x" } });
        let never = Arc::new(AtomicBool::new(false));
        std::thread::scope(|scope| {
            scope.spawn(|| front.run(&json!(1), &params, &never));
            let asked = loop {
                if let Some(message) = written.messages().into_iter().find(|message| message["method"] == "roots/list") {
                    break message;
                }
                std::thread::sleep(Duration::from_millis(2));
            };
            let folder = url::Url::from_file_path(scratch.join("second")).unwrap();
            front.receive(scope, json!({ "jsonrpc": "2.0", "id": asked["id"], "result": { "roots": [{ "uri": folder.as_str() }] } }));
        });
        let answer = written.messages().into_iter().find(|message| message["id"] == 1).unwrap();
        assert_eq!(answer["result"]["structuredContent"]["blockers"][0]["message"], "second", "{answer}");
        let write = json!({ "name": "hoi4.idea_write", "arguments": { "workspaceId": "first", "operation": "remove", "id": "x" } });
        front.run(&json!(2), &write, &never);
        let answer = written.messages().into_iter().find(|message| message["id"] == 2).unwrap();
        assert_eq!(answer["result"]["structuredContent"]["blockers"][0]["message"], "bound", "{answer}");
        std::fs::remove_dir_all(&scratch).ok();
    }
}
