//! Progress notifications of a call this server answers itself.
//!
//! Ported from `src/hoi4_agent_tools/mcp/server/progress.ts` (`progressReporter`,
//! `withProgressHeartbeat`): values only grow, and a long opaque stage sends a keep-alive every
//! ten seconds, which clients use to reset their request timeout.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use crate::stdio::Output;

pub const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

struct Latest {
    progress: Option<f64>,
    total: f64,
    message: String,
}

/// The reporter of one request. Without a progress token it sends nothing.
pub struct Progress<'a> {
    token: Option<Value>,
    output: &'a Output,
    latest: Mutex<Latest>,
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 { json!(value as i64) } else { json!(value) }
}

impl<'a> Progress<'a> {
    /// The reporter for `params._meta.progressToken` of a request.
    pub fn new(params: &Value, output: &'a Output) -> Self {
        let token = params.get("_meta").and_then(|meta| meta.get("progressToken")).filter(|token| token.is_string() || token.is_number()).cloned();
        Self { token, output, latest: Mutex::new(Latest { progress: None, total: 1.0, message: "Waiting for server execution capacity".to_owned() }) }
    }

    fn notify(&self, progress: f64, total: Option<f64>, message: &str) {
        let Some(token) = &self.token else { return };
        let mut params = json!({ "progressToken": token, "progress": number(progress) });
        if let Some(total) = total {
            params["total"] = number(total);
        }
        params["message"] = json!(message);
        self.output.send(&json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": params }));
    }

    pub fn report(&self, progress: f64, total: f64, message: &str) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.total = total;
        message.clone_into(&mut latest.message);
        let next = progress.min(total);
        if latest.progress.is_some_and(|before| next <= before) {
            return;
        }
        latest.progress = Some(next);
        self.notify(next, Some(total), message);
    }

    /// A keep-alive: the next larger number, so it invents no finished work.
    pub fn pulse(&self) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let next = latest.progress.map_or(0.0, |before| before + before.abs().max(1.0) * f64::EPSILON * 2.0);
        latest.progress = Some(next);
        let total = (next <= latest.total).then_some(latest.total);
        self.notify(next, total, &latest.message);
    }

    /// Pulses at once and then every `interval` until the sender of `done` is dropped.
    pub fn keep_alive(&self, done: &Receiver<()>, interval: Duration) {
        if self.token.is_none() {
            return;
        }
        loop {
            self.pulse();
            if done.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_only_grow_and_pulses_repeat_the_last_message() {
        let (output, written) = Output::recording();
        let progress = Progress::new(&json!({ "_meta": { "progressToken": "t" } }), &output);
        progress.pulse();
        progress.report(1.0, 3.0, "one");
        progress.report(1.0, 3.0, "again");
        progress.pulse();
        progress.report(3.0, 3.0, "done");
        let sent: Vec<Value> = written.messages().into_iter().map(|message| message["params"].clone()).collect();
        assert_eq!(sent.len(), 4, "a value that does not grow is not sent: {sent:?}");
        assert_eq!(sent[0], json!({ "progressToken": "t", "progress": 0, "total": 1, "message": "Waiting for server execution capacity" }));
        assert_eq!(sent[1], json!({ "progressToken": "t", "progress": 1, "total": 3, "message": "one" }));
        assert!(sent[2]["progress"].as_f64().unwrap() > 1.0);
        assert_eq!(sent[2]["message"], "again");
        assert_eq!(sent[3]["progress"], 3);
        let silent = Progress::new(&json!({}), &output);
        silent.pulse();
        assert_eq!(written.messages().len(), 4, "no token, no notification");
    }
}
