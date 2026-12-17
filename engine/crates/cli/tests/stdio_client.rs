//! `hoi4-agent-tools` driven as an external MCP client drives it: a child process spoken to over
//! newline-delimited JSON-RPC on stdin and stdout, with a scratch home so it reads no real
//! configuration or mod folder.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Server {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    scratch: PathBuf,
}

impl Server {
    fn start() -> Self {
        let scratch = std::env::temp_dir().join(format!("hoi4-at-stdio-{}", std::process::id()));
        let docs = scratch.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let config = scratch.join("config.json");
        std::fs::write(&config, json!({ "version": 1, "docsRoot": docs, "workspaces": [] }).to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_hoi4-agent-tools"));
        command.current_dir(&scratch).env("HOI4_AGENT_CONFIG", &config).env_remove("HOI4_AGENT_TOOLS_PROFILES").env_remove("HOI4_GAME_ROOT");
        for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
            command.env(name, &scratch);
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start hoi4-agent-tools");
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, input, output, scratch }
    }

    fn send(&mut self, message: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, message: &Value) -> Value {
        self.send(message);
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("stdout carries only JSON-RPC, got {line:?}"));
        assert_eq!(answer["id"], message["id"], "{answer}");
        answer
    }

    fn close(mut self) -> Option<i32> {
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status.code();
            }
            if Instant::now() > deadline {
                self.child.kill().ok();
                panic!("the server did not exit when stdin closed");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut self.output, &mut rest).unwrap();
        assert!(rest.trim().is_empty(), "nothing unanswered after stdin closes: {rest:?}");
        std::fs::remove_dir_all(&self.scratch).ok();
        status
    }
}

#[test]
fn an_external_client_initializes_lists_and_calls_tools() {
    let mut server = Server::start();
    let initialized = server.request(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "external", "version": "1" } } }));
    assert_eq!(initialized["result"]["serverInfo"]["name"], "hoi4-agent-tools", "{initialized}");
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    assert!(initialized["result"]["capabilities"]["tools"].is_object(), "{initialized}");
    server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let listed = server.request(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
    assert_eq!(names.len(), 13, "the stdio default is the core profile: {names:?}");
    assert!(names.contains(&"hoi4.reference_search"), "{names:?}");

    let unknown = server.request(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "hoi4.nothing", "arguments": {} } }));
    assert_eq!(unknown["result"]["isError"], true);
    assert_eq!(unknown["result"]["content"][0]["text"], "MCP error -32602: Tool hoi4.nothing not found");

    let invalid = server.request(&json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "hoi4.reference_search", "arguments": { "query": "x", "nope": 1 } } }));
    assert_eq!(invalid["result"]["isError"], true, "{invalid}");
    assert_eq!(invalid["result"]["structuredContent"]["code"], "INVALID_ARGUMENTS", "{invalid}");

    let ping = server.request(&json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }));
    assert_eq!(ping["result"], json!({}));
    let missing = server.request(&json!({ "jsonrpc": "2.0", "id": 6, "method": "no/such" }));
    assert_eq!(missing["error"]["code"], -32601, "{missing}");

    assert_eq!(server.close(), Some(0));
}

#[test]
fn the_version_flag_prints_the_package_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_hoi4-agent-tools")).arg("--version").output().unwrap();
    assert!(output.status.success());
    let version = String::from_utf8_lossy(&output.stdout);
    assert!(version.trim().split('.').count() == 3, "{version}");
}
