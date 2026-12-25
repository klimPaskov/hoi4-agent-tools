//! Path and time helpers with Node semantics.
//!
//! New in packet at5-health. `path.resolve` and `path.isAbsolute` are lexical in Node, so these are
//! too; every path is handled with forward slashes and handed to the file system as it is (Windows
//! accepts them).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// `path.isAbsolute` of the platform the server runs on.
pub fn is_absolute(path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    if cfg!(windows) {
        let bytes = path.as_bytes();
        return path.starts_with('\\') || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'/' || bytes[2] == b'\\'));
    }
    false
}

/// Backslashes to forward slashes, as `replaceAll('\\', '/')`.
pub fn slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// `path.resolve(root, relative)` with forward slashes.
pub fn resolve(root: &str, relative: &str) -> String {
    let joined = if is_absolute(relative) { slashes(relative) } else { format!("{}/{}", slashes(root), slashes(relative)) };
    let (prefix, rest) = split_prefix(&joined);
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("{prefix}/{}", parts.join("/")).trim_end_matches('/').to_string()
}

fn split_prefix(path: &str) -> (&str, &str) {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (&path[..2], &path[2..]);
    }
    ("", path)
}

/// Whether `candidate` is below `root` as `candidate.startsWith(path.resolve(root) + path.sep)`.
pub fn below(root: &str, candidate: &str) -> bool {
    let root = resolve(root, ".");
    candidate.starts_with(&format!("{root}/"))
}

/// `path.dirname`.
pub fn dirname(path: &str) -> String {
    let path = slashes(path);
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => ".".to_string(),
    }
}

/// `path.basename`.
pub fn basename(path: &str) -> String {
    let path = slashes(path);
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or("").to_string()
}

/// The modification time of a file in milliseconds, as `stat.mtimeMs`.
pub fn mtime_ms(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_secs() as f64 * 1000.0 + f64::from(since.subsec_nanos()) / 1_000_000.0)
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: f64) -> String {
    let ms = ms.trunc() as i64;
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// `Date.parse` of an ISO string of the form `iso` writes, in milliseconds.
pub fn parse_iso(text: &str) -> Option<f64> {
    let b = text.as_bytes();
    if b.len() != 24 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'.' || b[23] != b'Z' {
        return None;
    }
    let n = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hour, minute, second, milli) = (n(11..13)?, n(14..16)?, n(17..19)?, n(20..23)?);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + milli) as f64)
}

pub fn to_path(path: &str) -> PathBuf {
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_lexically() {
        assert_eq!(resolve("/a/b", "../c/./d"), "/a/c/d");
        assert_eq!(resolve("C:\\a\\b", "x\\y"), "C:/a/b/x/y");
        assert!(below("/a/b", "/a/b/c"));
        assert!(!below("/a/b", "/a/bc"));
        assert!(!below("/a/b", &resolve("/a/b", "../x")));
    }

    #[test]
    fn iso_round_trips() {
        assert_eq!(iso(0.0), "1970-01-01T00:00:00.000Z");
        let ms = 1_765_000_000_123.0;
        assert_eq!(parse_iso(&iso(ms)), Some(ms));
        assert_eq!(iso(1_765_000_000_123.0), "2025-12-06T05:46:40.123Z");
    }
}
