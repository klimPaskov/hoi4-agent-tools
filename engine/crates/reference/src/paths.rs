//! Path rules the TypeScript server gets from `node:path` and `fs.realpath`.
//!
//! New in the all-Rust port: `canonical` is `fs.promises.realpath`, `relative` is `path.relative`
//! and `is_within` is `isWithin` in `src/hoi4_agent_tools/core/workspace.ts`.

use std::path::{Component, Path, PathBuf};

/// `realpath`: the real path without the `\\?\` prefix Windows adds to a canonical path.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    Ok(strip_verbatim(real))
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// `path.resolve` without the working directory: `.` and `..` folded away.
pub fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn fold(text: &str) -> String {
    if cfg!(windows) { text.to_lowercase() } else { text.to_owned() }
}

fn parts(path: &Path) -> Vec<String> {
    normalise(path).components().map(|component| component.as_os_str().to_string_lossy().into_owned()).collect()
}

/// `path.relative(from, to)` with forward slashes (the callers replace backslashes anyway).
pub fn relative(from: &Path, to: &Path) -> String {
    let (from_parts, to_parts) = (parts(from), parts(to));
    let mut common = 0;
    while common < from_parts.len() && common < to_parts.len() && fold(&from_parts[common]) == fold(&to_parts[common]) {
        common += 1;
    }
    // Different drives share no root: the answer is the target path itself.
    if common == 0 && cfg!(windows) && from_parts.first().is_some() && to_parts.first().is_some() {
        return to_parts.join("/");
    }
    let mut out: Vec<String> = from_parts[common..].iter().map(|_| "..".to_owned()).collect();
    out.extend(to_parts[common..].iter().cloned());
    out.join("/")
}

/// `isWithin(root, candidate)`.
pub fn is_within(root: &Path, candidate: &Path) -> bool {
    let relative = relative(root, candidate);
    if relative.is_empty() {
        return true;
    }
    !(relative.starts_with("../") || relative == ".." || Path::new(&relative).is_absolute() || (cfg!(windows) && relative.as_bytes().get(1) == Some(&b':')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_and_within_follow_node_path() {
        assert_eq!(relative(Path::new("/a/b"), Path::new("/a/b/c/d.md")), "c/d.md");
        assert_eq!(relative(Path::new("/a/b"), Path::new("/a/x")), "../x");
        assert!(is_within(Path::new("/a/b"), Path::new("/a/b")));
        assert!(is_within(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(!is_within(Path::new("/a/b"), Path::new("/a/c")));
        assert!(!is_within(Path::new("/a/b"), Path::new("/a")));
    }
}
