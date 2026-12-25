//! The record each server process keeps in the server state root, and the resource that lists them.
//!
//! Ported from `src/hoi4_agent_tools/core/server-registry.ts` (`ServerRegistry`) and
//! `server-status-resource.ts`. The files have the same form, so servers of an earlier version
//! that share the state root are listed together with this one. The memory of a session includes
//! the TypeScript part, which keeps no record of its own.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use hoi4_core::canonical::canonical_json;
use serde_json::{Map, Value, json};

use crate::stdio::StdioLifetime;

pub const STATUS_URI: &str = "hoi4-agent://server/status";
pub const HEARTBEAT_MS: u64 = 60_000;
/// A record this old without an update belongs to a process that is blocked or gone.
const STALE_MS: u64 = 5 * HEARTBEAT_MS;
/// A record silent for this long belongs to an ended process whose id was used again.
const ABANDONED_MS: u64 = 24 * STALE_MS;
const MAX_RECORDS: usize = 512;
const LIMITS: [&str; 6] = ["maxConcurrentTools", "maxSharedTools", "jobDeadlineSeconds", "jobCancelGraceSeconds", "stdioIdleExitMinutes", "jobWorkerMaxHeapMiB"];

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// `new Date(ms).toISOString()`.
pub fn iso_time(ms: u64) -> String {
    let (days, rest) = (ms / 86_400_000, ms % 86_400_000);
    // Days since 0000-03-01, in eras of 400 years.
    let shifted = days + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1_000 % 60, rest % 1_000)
}

/// The milliseconds of a time [`iso_time`] wrote.
fn parse_time(text: &str) -> Option<u64> {
    let digits = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    let (year, month, day) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    let (hour, minute, second) = (digits(11, 13)?, digits(14, 16)?, digits(17, 19)?);
    let milliseconds = if text.len() == 24 { digits(20, 23)? } else { 0 };
    if !text.ends_with('Z') || year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let shifted_year = year - u64::from(month <= 2);
    let (era, year_of_era) = (shifted_year / 400, shifted_year % 400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1_000 + milliseconds)
}

/// The record of this process.
pub struct ServerRecord {
    version: Value,
    transport: &'static str,
    started_ms: u64,
    directory: Option<PathBuf>,
    /// The client traffic of a stdio session.
    lifetime: Option<Arc<Mutex<StdioLifetime>>>,
    /// The process id of the TypeScript part, 0 while it does not run.
    part: Arc<AtomicU32>,
}

impl ServerRecord {
    pub fn new(
        version: Value,
        transport: &'static str,
        state_root: Option<&str>,
        lifetime: Option<Arc<Mutex<StdioLifetime>>>,
        part: Arc<AtomicU32>,
    ) -> Self {
        Self { version, transport, started_ms: now_ms(), directory: state_root.map(|root| Path::new(root).join("servers")), lifetime, part }
    }

    fn current(&self) -> Value {
        let part = self.part.load(Ordering::Acquire);
        let memory = |pid: u32| hoi4_os::resident_bytes(pid).unwrap_or(0);
        let mut record = json!({
            "pid": std::process::id(),
            "version": self.version,
            "transport": self.transport,
            "startedAt": iso_time(self.started_ms),
            "updatedAt": iso_time(now_ms()),
            "rssBytes": memory(std::process::id()) + if part == 0 { 0 } else { memory(part) },
            // The share of a JavaScript heap; other readers of the record require the member.
            "heapUsedBytes": 0,
        });
        if let Some(lifetime) = &self.lifetime {
            record["lastActivityAt"] = json!(iso_time(lifetime.lock().unwrap_or_else(PoisonError::into_inner).last_activity_ms()));
        }
        record
    }

    /// Writes the record, when the state root exists: the first call that needs a workspace
    /// creates and checks it.
    pub fn beat(&self) {
        let Some(directory) = self.directory.as_deref().filter(|directory| directory.parent().is_some_and(Path::is_dir)) else { return };
        if fs::create_dir_all(directory).is_err() {
            return;
        }
        let file = directory.join(format!("{}.json", std::process::id()));
        let temporary = directory.join(format!("{}.json.{}.tmp", std::process::id(), now_ms()));
        if fs::write(&temporary, format!("{}\n", self.current())).and_then(|()| fs::rename(&temporary, &file)).is_err() {
            let _ = fs::remove_file(&temporary);
        }
    }

    /// Removes the record when the server ends.
    pub fn remove(&self) {
        if let Some(directory) = &self.directory {
            let _ = fs::remove_file(directory.join(format!("{}.json", std::process::id())));
        }
    }

    /// `readServerStatus`: every server that shares the state root. Records of ended processes
    /// are removed on the way.
    pub fn read(&self, configuration: &Value) -> Value {
        let now = now_ms();
        let current = self.current();
        let mut servers: Vec<Value> = Vec::new();
        let mut removed = 0;
        let names: Vec<String> = self
            .directory
            .iter()
            .filter_map(|directory| fs::read_dir(directory).ok())
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        let numeric = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        for name in &names {
            // A temporary file that a failed rename left.
            let written = name.strip_suffix(".tmp").and_then(|name| name.split_once(".json.")).filter(|(pid, _)| numeric(pid)).and_then(|(_, at)| at.parse::<u64>().ok());
            if let (Some(directory), Some(written)) = (&self.directory, written)
                && now.saturating_sub(written) > STALE_MS
            {
                let _ = fs::remove_file(directory.join(name));
            }
        }
        for name in names.iter().filter(|name| name.strip_suffix(".json").is_some_and(numeric)).take(MAX_RECORDS) {
            let Some(file) = self.directory.as_ref().map(|directory| directory.join(name)) else { continue };
            let record = fs::read(&file).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            let Some((mut record, pid, updated)) = record.and_then(|record| {
                let pid = u32::try_from(record.get("pid")?.as_u64()?).ok()?;
                let updated = parse_time(record.get("updatedAt")?.as_str()?)?;
                record.get("rssBytes")?.as_u64()?;
                record.is_object().then_some((record, pid, updated))
            }) else {
                continue;
            };
            if pid == std::process::id() {
                continue;
            }
            let age = now.saturating_sub(updated);
            if !hoi4_os::process_state(pid).maybe_alive() || age > ABANDONED_MS {
                removed += 1;
                let _ = fs::remove_file(&file);
                continue;
            }
            record["state"] = json!(if age > STALE_MS { "stale" } else { "live" });
            servers.push(record);
        }
        let mut own = current.clone();
        own["state"] = json!("live");
        servers.push(own);
        let order = |record: &Value| (std::cmp::Reverse(record["rssBytes"].as_u64()), record["pid"].as_u64());
        servers.sort_by_key(order);
        let limits: Map<String, Value> = LIMITS.iter().filter_map(|key| Some(((*key).to_owned(), configuration.get(*key)?.clone()))).collect();
        let status = json!({ "current": current, "servers": servers, "removed": removed, "limits": limits });
        json!({ "contents": [{ "uri": STATUS_URI, "mimeType": "application/json", "text": format!("{}\n", canonical_json(&status)) }] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_and_read_as_javascript_writes_them() {
        for (ms, text) in [(0, "1970-01-01T00:00:00.000Z"), (951_782_400_000, "2000-02-29T00:00:00.000Z"), (1_798_214_745_678, "2026-12-25T16:05:45.678Z")] {
            assert_eq!(iso_time(ms), text);
            assert_eq!(parse_time(text), Some(ms));
        }
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn lists_live_servers_and_removes_records_of_ended_ones() {
        let root = std::env::temp_dir().join(format!("hoi4-server-record-{}", std::process::id()));
        let servers = root.join("servers");
        fs::create_dir_all(&servers).unwrap();
        let ended = 2_000_000_000_u32;
        fs::write(servers.join(format!("{ended}.json")), json!({ "pid": ended, "updatedAt": iso_time(now_ms()), "rssBytes": 1 }).to_string()).unwrap();
        fs::write(servers.join("7.json"), "broken").unwrap();
        let lifetime = Arc::new(Mutex::new(StdioLifetime::new(0, Box::new(|_| true), 0, 5_000, now_ms())));
        let record = ServerRecord::new(json!("9.9.9"), "stdio", root.to_str(), Some(lifetime), Arc::default());
        record.beat();
        let own = servers.join(format!("{}.json", std::process::id()));
        assert!(own.is_file());
        let answer = record.read(&json!({ "maxConcurrentTools": 2, "plugins": [] }));
        let status: Value = serde_json::from_str(answer["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status["servers"].as_array().unwrap().len(), 1, "{status}");
        assert_eq!(status["servers"][0]["state"], "live");
        assert_eq!(status["limits"], json!({ "maxConcurrentTools": 2 }));
        assert!(status["current"]["rssBytes"].as_u64().unwrap() > 0, "{status}");
        record.remove();
        assert!(!own.exists());
        fs::remove_dir_all(&root).ok();
    }
}
