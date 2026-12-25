//! Small file-system helpers shared by the job store and the capacity slots.
//!
//! Adapted from `src/hoi4_agent_tools/core/windows-sharing.ts` and `src/hoi4_agent_tools/core/canonical.ts`
//! (`secureId`), commit `b55a8aad`.

use std::io;
use std::path::Path;

use crate::clock::{CancelToken, Clock};
use crate::error::{JobError, JobResult};

/// Backoff before retry `attempt + 1`: 5, 10, 20, 40, 80, then 100 milliseconds.
pub fn sharing_retry_delay(attempt: u32) -> u64 {
    (5_u64 << (attempt.saturating_sub(1).min(5))).min(100)
}

/// Whether an error is what Windows reports while another handle blocks a replacement or a removed
/// name is still delete-pending (Node: `EPERM`, `EBUSY`, `EACCES`). Never true elsewhere.
pub fn is_sharing_violation(error: &io::Error, windows: bool) -> bool {
    windows && (error.kind() == io::ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(5 | 32 | 33)))
}

/// Retries one idempotent step while Windows reports a transient sharing violation, at most
/// `max_attempts` times (200 by default, spanning roughly twenty seconds).
pub fn retry_windows_sharing<T>(
    clock: &dyn Clock,
    cancel: &CancelToken,
    windows: bool,
    max_attempts: u32,
    mut operation: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut attempt = 1;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if !is_sharing_violation(&error, windows) || attempt >= max_attempts {
                    return Err(error);
                }
                if cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                clock.sleep(sharing_retry_delay(attempt), cancel);
                attempt += 1;
            }
        }
    }
}

pub const DEFAULT_SHARING_ATTEMPTS: u32 = 200;

/// A random id such as `job_0123abcd-...`, in the `secureId` shape (a version 4 UUID after the prefix).
pub fn secure_id(prefix: &str) -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source is unavailable");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{prefix}_{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// A uniform number in `[0, 1)` for jitter.
pub fn random_unit() -> f64 {
    let mut bytes = [0_u8; 4];
    getrandom::fill(&mut bytes).expect("the operating system's random source is unavailable");
    f64::from(u32::from_le_bytes(bytes)) / (f64::from(u32::MAX) + 1.0)
}

/// Refuses a symbolic link or junction at `path`; a missing path is fine (`assertUnlinked`).
pub fn assert_unlinked(path: &Path) -> JobResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(JobError::new("JOB_RECORD_UNSAFE", "Persistent job storage cannot use symbolic links or junctions"))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(JobError::io("job storage cannot be inspected", &error)),
    }
}

/// Creates a directory and its parents; on POSIX every folder it makes is private (`0o700`).
pub fn create_private_directories(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(directory)
    }
}

/// Creates a file that must not exist, privately, and writes `bytes` (empty for a lease).
pub fn create_new_private(path: &Path, bytes: &[u8]) -> io::Result<std::fs::File> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    #[test]
    fn backs_off_5_10_20_40_80_then_100() {
        let delays: Vec<u64> = (1..=8).map(sharing_retry_delay).collect();
        assert_eq!(delays, vec![5, 10, 20, 40, 80, 100, 100, 100]);
    }

    #[test]
    fn retries_only_finite_sharing_violations_on_windows() {
        let clock = FakeClock::new(0, 1_000);
        let token = CancelToken::new();
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let mut calls = 0;
        let result = retry_windows_sharing(clock.as_ref(), &token, true, 4, || {
            calls += 1;
            if calls < 3 { Err(denied()) } else { Ok(calls) }
        });
        assert_eq!(result.unwrap(), 3);
        let mut calls = 0;
        let result: io::Result<()> = retry_windows_sharing(clock.as_ref(), &token, true, 4, || {
            calls += 1;
            Err(denied())
        });
        assert!(result.is_err());
        assert_eq!(calls, 4);
        // Other platforms never retry, and other errors are never retried.
        let mut calls = 0;
        let _: io::Result<()> = retry_windows_sharing(clock.as_ref(), &token, false, 4, || {
            calls += 1;
            Err(denied())
        });
        assert_eq!(calls, 1);
        let mut calls = 0;
        let _: io::Result<()> = retry_windows_sharing(clock.as_ref(), &token, true, 4, || {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(calls, 1);
    }

    #[test]
    fn makes_secure_ids_in_the_uuid_shape() {
        let id = secure_id("job");
        assert_eq!(id.len(), 40);
        assert_eq!(&id[18..19], "4");
        assert_ne!(id, secure_id("job"));
    }
}
