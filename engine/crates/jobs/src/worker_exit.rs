//! Why a worker process stopped.
//!
//! Adapted from `src/hoi4_agent_tools/core/worker-exit.ts`, commit `b55a8aad`. The TypeScript
//! patterns for a V8 heap exhaustion stay, so a record or log written by a Node worker is still
//! classified; the patterns for a Rust allocation failure are new.

use std::sync::OnceLock;

use fancy_regex::Regex;

/// What a worker process reported when the operating system ended it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerExitEvidence {
    pub code: Option<i64>,
    /// The signal name, for example `SIGKILL`.
    pub signal: Option<String>,
    /// Last bytes the worker wrote to its standard error; never reported verbatim.
    pub stderr_tail: String,
    /// The supervising host stopped this worker itself (deadline or cancellation).
    pub stopped_by_host: bool,
    /// Heap ceiling the worker was started with, in MiB, when it had one.
    pub heap_limit_mib: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerExitCause {
    HeapOutOfMemory,
    NativeOutOfMemory,
    NativeCrash,
    StoppedByHost,
    TerminatedExternally,
    UncaughtError,
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerExitReport {
    pub cause: WorkerExitCause,
    /// Fixed-vocabulary description that contains no paths or source text.
    pub message: String,
}

/// Reports an uncaught failure without logging its potentially private message: only an
/// allow-listed code reaches the line.
pub fn worker_error_marker(code: Option<&str>) -> String {
    let valid = code.filter(|code| !code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'));
    format!("worker-error: {}\n", valid.unwrap_or("UNCLASSIFIED"))
}

/// Windows status codes a crashed native module or the C runtime leaves as the exit code.
const WINDOWS_CRASH_CODES: [(u32, &str); 5] = [
    (0xc000_0005, "access violation"),
    (0xc000_00fd, "native stack overflow"),
    (0xc000_0409, "fast-fail abort"),
    (0xc000_0374, "heap corruption"),
    (0x8000_0003, "breakpoint abort"),
];
const CRASH_SIGNALS: [&str; 5] = ["SIGSEGV", "SIGABRT", "SIGILL", "SIGBUS", "SIGFPE"];

fn heap_oom() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"(?i)JavaScript heap out of memory|Reached heap limit|Ineffective mark-compacts").expect("pattern compiles"))
}

fn native_oom() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"(?i)Allocation failed - process out of memory|std::bad_alloc|Array buffer allocation failed|out of memory|memory allocation of \d+ bytes failed",
        )
        .expect("pattern compiles")
    })
}

fn reported_error() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"(?m)^worker-error: ([A-Z0-9_]{1,64})\r?$").expect("pattern compiles"))
}

fn unsigned_exit_code(code: i64) -> i64 {
    if code < 0 { code & 0xffff_ffff } else { code }
}

/// Decides, from the exit status and the worker's last stderr, why a worker stopped.
pub fn classify_worker_exit(evidence: &WorkerExitEvidence) -> WorkerExitReport {
    let status = match &evidence.signal {
        None => format!("exit code {}", evidence.code.map_or("none".to_owned(), |code| code.to_string())),
        Some(signal) => format!("signal {signal}{}", evidence.code.map_or(String::new(), |code| format!(", exit code {code}"))),
    };
    let report = |cause, message: String| WorkerExitReport { cause, message };
    if evidence.stopped_by_host {
        return report(WorkerExitCause::StoppedByHost, format!("The worker was stopped by its supervising server ({status})"));
    }
    if heap_oom().is_match(&evidence.stderr_tail).unwrap_or(false) {
        let limit = evidence.heap_limit_mib.map_or(String::new(), |limit| format!(" of {limit} MiB"));
        return report(
            WorkerExitCause::HeapOutOfMemory,
            format!("The worker exhausted its V8 heap limit{limit} ({status}); narrow the request or raise jobWorkerMaxHeapMiB"),
        );
    }
    if native_oom().is_match(&evidence.stderr_tail).unwrap_or(false) {
        return report(
            WorkerExitCause::NativeOutOfMemory,
            format!("The worker could not allocate native memory ({status}); close other memory-heavy processes or request fewer or smaller render variants"),
        );
    }
    let crash = evidence.code.and_then(|code| {
        let unsigned = unsigned_exit_code(code);
        WINDOWS_CRASH_CODES.iter().find(|(status_code, _)| i64::from(*status_code) == unsigned).map(|(_, name)| *name)
    });
    if crash.is_some() || evidence.signal.as_deref().is_some_and(|signal| CRASH_SIGNALS.contains(&signal)) {
        let name = crash.map_or(String::new(), |name| format!(" ({name})"));
        return report(WorkerExitCause::NativeCrash, format!("The worker crashed in native code{name} ({status}); this is not a memory-limit failure"));
    }
    if evidence.signal.is_some() {
        return report(WorkerExitCause::TerminatedExternally, format!("The worker was terminated from outside the server ({status})"));
    }
    if let Ok(Some(captures)) = reported_error().captures(&evidence.stderr_tail)
        && let Some(code) = captures.get(1)
    {
        return report(
            WorkerExitCause::UncaughtError,
            format!(
                "The worker stopped on an uncaught job error {} ({status}); the retained stderr log records its diagnostic code without source text",
                code.as_str()
            ),
        );
    }
    report(WorkerExitCause::Exited, format!("The worker exited without publishing a terminal job outcome ({status})"))
}

const MIB: u64 = 1024 * 1024;
const MINIMUM_DEFAULT_HEAP_MIB: u64 = 2_048;
const MAXIMUM_DEFAULT_HEAP_MIB: u64 = 8_192;

/// The memory ceiling for job workers when none is configured: a quarter of physical memory
/// within fixed bounds, so one worker cannot use the machine.
pub fn default_worker_heap_mib(physical_bytes: u64) -> u64 {
    (physical_bytes / MIB / 4).clamp(MINIMUM_DEFAULT_HEAP_MIB, MAXIMUM_DEFAULT_HEAP_MIB)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(code: Option<i64>, signal: Option<&str>, stderr: &str) -> WorkerExitEvidence {
        WorkerExitEvidence { code, signal: signal.map(str::to_owned), stderr_tail: stderr.to_owned(), stopped_by_host: false, heap_limit_mib: None }
    }

    #[test]
    fn logs_only_a_bounded_marker() {
        assert_eq!(worker_error_marker(Some("ENOENT")), "worker-error: ENOENT\n");
        assert_eq!(worker_error_marker(Some("C:\\private\\path")), "worker-error: UNCLASSIFIED\n");
        assert_eq!(worker_error_marker(None), "worker-error: UNCLASSIFIED\n");
        assert_eq!(worker_error_marker(Some(&"A".repeat(65))), "worker-error: UNCLASSIFIED\n");
    }

    #[test]
    fn names_heap_exhaustion_with_its_limit_and_does_not_guess_otherwise() {
        let mut with_limit = evidence(Some(134), None, "FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory");
        with_limit.heap_limit_mib = Some(2048);
        let report = classify_worker_exit(&with_limit);
        assert_eq!(report.cause, WorkerExitCause::HeapOutOfMemory);
        assert!(report.message.contains("2048 MiB") && report.message.contains("exit code 134"));
        assert_eq!(classify_worker_exit(&evidence(Some(1), None, "")).cause, WorkerExitCause::Exited);
        let native = classify_worker_exit(&evidence(Some(134), None, "memory allocation of 8589934592 bytes failed"));
        assert_eq!(native.cause, WorkerExitCause::NativeOutOfMemory);
    }

    #[test]
    fn separates_native_crashes_external_termination_host_stops_and_reported_errors() {
        assert_eq!(classify_worker_exit(&evidence(Some(0xc000_0005_u32 as i64), None, "")).cause, WorkerExitCause::NativeCrash);
        assert_eq!(classify_worker_exit(&evidence(Some(-1_073_741_819), None, "")).cause, WorkerExitCause::NativeCrash);
        assert_eq!(classify_worker_exit(&evidence(None, Some("SIGSEGV"), "")).cause, WorkerExitCause::NativeCrash);
        assert_eq!(classify_worker_exit(&evidence(None, Some("SIGKILL"), "")).cause, WorkerExitCause::TerminatedExternally);
        let mut stopped = evidence(None, Some("SIGKILL"), "");
        stopped.stopped_by_host = true;
        assert_eq!(classify_worker_exit(&stopped).cause, WorkerExitCause::StoppedByHost);
        let reported = classify_worker_exit(&evidence(Some(1), None, "noise\nworker-error: EACCES\n"));
        assert_eq!(reported.cause, WorkerExitCause::UncaughtError);
        assert!(reported.message.contains("EACCES"));
    }

    #[test]
    fn sizes_the_default_worker_memory_within_fixed_bounds() {
        let gib = 1024 * MIB;
        assert_eq!(default_worker_heap_mib(2 * gib), 2_048);
        assert_eq!(default_worker_heap_mib(16 * gib), 4_096);
        assert_eq!(default_worker_heap_mib(128 * gib), 8_192);
    }
}
