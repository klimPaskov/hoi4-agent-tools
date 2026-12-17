//! Time, waiting and cancellation, injected so tests run on a fake clock.
//!
//! New in the port. The TypeScript code uses `Date.now`, `setTimeout` and `AbortSignal`; this
//! file gives the Rust code the same three things behind small types. A wait always takes the
//! [`Clock`], so a test advances time without sleeping and a loop that never ends fails by its
//! iteration cap instead of hanging.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::{JobError, JobResult};

/// Milliseconds since the Unix epoch and a way to wait.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    /// Waits `ms` milliseconds, or less when `cancel` fires first. Returns whether it was cancelled.
    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool;
}

/// The real clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or_default()
    }

    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_millis(ms);
        loop {
            if cancel.is_cancelled() {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
    }
}

/// A clock that only moves when something sleeps. A sleep adds its duration at once and counts;
/// after `limit` sleeps the next one panics, so a loop that waits for something that never
/// happens fails fast.
#[derive(Debug)]
pub struct FakeClock {
    now: AtomicI64,
    sleeps: AtomicU64,
    limit: u64,
}

impl FakeClock {
    pub fn new(start_ms: i64, sleep_limit: u64) -> Arc<Self> {
        Arc::new(Self { now: AtomicI64::new(start_ms), sleeps: AtomicU64::new(0), limit: sleep_limit })
    }

    pub fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn sleeps(&self) -> u64 {
        self.sleeps.load(Ordering::SeqCst)
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool {
        let count = self.sleeps.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(count <= self.limit, "the fake clock was asked to sleep more than {} times: a wait never ended", self.limit);
        self.now.fetch_add(ms as i64, Ordering::SeqCst);
        // Yield so another thread can make the progress the sleeper waits for.
        std::thread::yield_now();
        cancel.is_cancelled()
    }
}

type Waker = Box<dyn Fn() + Send + Sync>;

struct CancelState {
    cancelled: AtomicBool,
    reason: Mutex<Option<JobError>>,
    wakers: Mutex<Vec<(u64, Waker)>>,
    next_waker: AtomicU64,
    parent: Option<CancelToken>,
}

/// A cancellation flag with a reason: the `AbortSignal` of the Rust code. Clones share it.
#[derive(Clone)]
pub struct CancelToken {
    state: Arc<CancelState>,
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken").field("cancelled", &self.is_cancelled()).finish()
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::build(None)
    }

    fn build(parent: Option<CancelToken>) -> Self {
        Self {
            state: Arc::new(CancelState {
                cancelled: AtomicBool::new(false),
                reason: Mutex::new(None),
                wakers: Mutex::new(Vec::new()),
                next_waker: AtomicU64::new(0),
                parent,
            }),
        }
    }

    /// A token that is also cancelled when this one is (`AbortSignal.any` with a fresh controller).
    pub fn child(&self) -> Self {
        Self::build(Some(self.clone()))
    }

    pub fn cancel(&self) {
        self.cancel_with(JobError::aborted("The operation was cancelled"));
    }

    /// Cancels with a reason; the first reason stays.
    pub fn cancel_with(&self, reason: JobError) {
        let mut slot = self.state.reason.lock().expect("cancel reason lock");
        if slot.is_none() {
            *slot = Some(reason);
        }
        drop(slot);
        self.state.cancelled.store(true, Ordering::SeqCst);
        let wakers = self.state.wakers.lock().expect("cancel waker lock");
        for (_, waker) in wakers.iter() {
            waker();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst) || self.state.parent.as_ref().is_some_and(CancelToken::is_cancelled)
    }

    /// The reason of the cancellation, once cancelled.
    pub fn reason(&self) -> Option<JobError> {
        if let Some(reason) = self.state.reason.lock().expect("cancel reason lock").clone() {
            return Some(reason);
        }
        self.state.parent.as_ref().and_then(CancelToken::reason)
    }

    /// `signal.throwIfAborted()`.
    pub fn check(&self) -> JobResult<()> {
        if self.is_cancelled() { Err(self.reason().unwrap_or_else(|| JobError::aborted("The operation was cancelled"))) } else { Ok(()) }
    }

    /// Runs `waker` whenever this token or an ancestor is cancelled, until the registration drops.
    pub fn on_cancel(&self, waker: impl Fn() + Send + Sync + 'static) -> WakerRegistration {
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(waker);
        let mut registrations = Vec::new();
        let mut cursor = Some(self.clone());
        while let Some(token) = cursor {
            let id = token.state.next_waker.fetch_add(1, Ordering::SeqCst);
            let copy = waker.clone();
            token.state.wakers.lock().expect("cancel waker lock").push((id, Box::new(move || copy())));
            registrations.push((token.clone(), id));
            cursor = token.state.parent.clone();
        }
        if self.is_cancelled() {
            waker();
        }
        WakerRegistration { registrations }
    }
}

/// Removes its waker from the token when dropped.
pub struct WakerRegistration {
    registrations: Vec<(CancelToken, u64)>,
}

impl Drop for WakerRegistration {
    fn drop(&mut self) {
        for (token, id) in &self.registrations {
            token.state.wakers.lock().expect("cancel waker lock").retain(|(existing, _)| existing != id);
        }
    }
}

/// An ISO 8601 UTC time with milliseconds, as `Date.toISOString` writes it.
pub fn iso_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1_000 % 60, rest % 1_000)
}

/// Parses what `z.iso.datetime()` accepts: `YYYY-MM-DDTHH:MM:SS`, optional fraction of any length,
/// and `Z`. Returns the milliseconds since the epoch, `None` for anything else.
pub fn parse_iso(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || !text.ends_with('Z') {
        return None;
    }
    let digits = |from: usize, to: usize| -> Option<i64> {
        let part = bytes.get(from..to)?;
        if part.iter().all(u8::is_ascii_digit) { std::str::from_utf8(part).ok()?.parse().ok() } else { None }
    };
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    let (hour, minute, second) = (digits(11, 13)?, digits(14, 16)?, digits(17, 19)?);
    let mut millis = 0_i64;
    let tail = &text[19..text.len() - 1];
    if !tail.is_empty() {
        let fraction = tail.strip_prefix('.')?;
        if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let padded: String = fraction.chars().chain(std::iter::repeat('0')).take(3).collect();
        millis = padded.parse().ok()?;
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if day > month_days[(month - 1) as usize] {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_iso_times() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(951_782_400_000), "2000-02-29T00:00:00.000Z");
        for ms in [0_i64, 1_795_000_000_123, 951_782_400_000, 4_102_444_800_999] {
            assert_eq!(parse_iso(&iso_from_ms(ms)), Some(ms));
        }
        assert_eq!(parse_iso("2026-12-10T10:00:00Z"), parse_iso("2026-12-10T10:00:00.000Z"));
        assert_eq!(parse_iso("2026-12-10T10:00:00.5Z"), parse_iso("2026-12-10T10:00:00.500Z").map(|v| v));
        assert_eq!(parse_iso("2026-12-10T10:00:00+01:00"), None);
        assert_eq!(parse_iso("2026-02-30T10:00:00Z"), None);
        assert_eq!(parse_iso("not a time"), None);
    }

    #[test]
    fn a_child_token_follows_its_parent_and_wakers_run_once_registered() {
        let parent = CancelToken::new();
        let child = parent.child();
        let hits = Arc::new(AtomicU64::new(0));
        let seen = hits.clone();
        let registration = child.on_cancel(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
        assert!(child.check().unwrap_err().is_abort());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        drop(registration);
    }

    #[test]
    fn the_fake_clock_moves_by_sleeping_and_stops_a_runaway_loop() {
        let clock = FakeClock::new(1_000, 3);
        let token = CancelToken::new();
        assert!(!clock.sleep(250, &token));
        assert_eq!(clock.now_ms(), 1_250);
        clock.sleep(1, &token);
        clock.sleep(1, &token);
        let result = std::panic::catch_unwind(|| clock.sleep(1, &CancelToken::new()));
        assert!(result.is_err());
    }
}
