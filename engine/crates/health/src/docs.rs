//! The installed game's documentation (and a user's script documentation) as sections.
//!
//! Ported from `src/hoi4_agent_tools/reference/service.ts` (`ReferenceService.inventory`,
//! `sectionize`, `withoutComments`, `sourceRoots` for the `game_doc` and `script_doc` kinds) in
//! packet at5-health. The reference packet's `hoi4-reference` crate will own the same inventory
//! for the search tools; the health tools read only these two kinds, so this is the minimal
//! reader they need (see the packet report).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use hoi4_engine::source_cache;
use hoi4_engine::symbol_index::reader;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::jsre;
use crate::util::slice_units;
use crate::view::{ToolError, ToolResult, View};

const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 2_000_000;
const MAX_TOTAL_BYTES: u64 = 32_000_000;
const MAX_SECTIONS: usize = 20_000;

/// One section of a documentation file, as the TypeScript `IndexedSection` without its terms.
#[derive(Debug, Clone)]
pub struct Section {
    pub id: String,
    pub revision: String,
    pub source: &'static str,
    pub title: String,
    pub heading: String,
    /// The canonical path of the file.
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub excerpt: String,
    pub authority: &'static str,
    pub lines: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Inventory {
    pub sections: Vec<Section>,
    pub files: usize,
    pub skipped: usize,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The canonical path without the `\\?\` prefix, the spelling Node's `realpath` gives.
pub fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    let text = canonical.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"UNC\") {
            return Ok(PathBuf::from(format!(r"\\{unc}")));
        }
        return Ok(PathBuf::from(rest));
    }
    Ok(canonical)
}

/// `referenceText`: UTF-16 with a byte order mark, else the source decoder.
fn reference_text(bytes: &[u8]) -> Result<String, ToolError> {
    if bytes.len() >= 2 && ((bytes[0] == 0xff && bytes[1] == 0xfe) || (bytes[0] == 0xfe && bytes[1] == 0xff)) {
        let payload = &bytes[2..];
        if !payload.len().is_multiple_of(2) {
            return Err(ToolError::new("REFERENCE_ENCODING_INVALID", "UTF-16 reference text has an incomplete code unit"));
        }
        let little = bytes[0] == 0xff;
        let units: Vec<u16> =
            payload.chunks_exact(2).map(|pair| if little { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) }).collect();
        return Ok(String::from_utf16_lossy(&units));
    }
    Ok(reader::decode(bytes).0.into_owned())
}

#[derive(Debug, Clone)]
struct Fence {
    character: char,
    length: usize,
    info: String,
}

/// A closing fence repeats the opening character at least as often and has no info string.
fn fence_marker(line: &str) -> Option<Fence> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| jsre::must(r"^\s*(`{3,}|~{3,})(.*)$", false));
    let caps = re.captures(line)?;
    let marker = &caps[1];
    Some(Fence { character: marker.chars().next()?, length: marker.chars().count(), info: crate::errorlog::js_trim(&caps[2]).to_string() })
}

fn closes(marker: &Option<Fence>, fence: &Fence) -> bool {
    marker.as_ref().is_some_and(|m| m.character == fence.character && m.length >= fence.length && m.info.is_empty())
}

/// `line.replace(inlineCode-aware comment removal)`: comments inside a line are cut out of the line
/// only, never from inside an inline code span.
fn strip_inline_comments(line: &str) -> String {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    let comment = COMMENT.get_or_init(|| jsre::must(r"<!--[\s\S]*?-->", false));
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut cleaned = String::new();
    let mut cursor = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].1 != '`' {
            i += 1;
            continue;
        }
        let mut run = 0;
        while i + run < chars.len() && chars[i + run].1 == '`' {
            run += 1;
        }
        let mut matched = None;
        for length in (1..=run).rev() {
            // The lazy body ends at the first later run of `length` backticks.
            let mut j = i + length;
            while j + length <= chars.len() {
                if chars[j..j + length].iter().all(|(_, c)| *c == '`') {
                    matched = Some(j + length);
                    break;
                }
                j += 1;
            }
            if matched.is_some() {
                break;
            }
        }
        if let Some(end) = matched {
            let start_byte = chars[i].0;
            let end_byte = chars.get(end).map_or(line.len(), |(b, _)| *b);
            cleaned.push_str(&comment.replace_all(&line[cursor..start_byte], ""));
            cleaned.push_str(&line[start_byte..end_byte]);
            cursor = end_byte;
            i = end;
        } else {
            i += 1;
        }
    }
    cleaned.push_str(&comment.replace_all(&line[cursor..], ""));
    cleaned.trim_end_matches(reader::is_js_space).to_string()
}

/// Markdown lines with every HTML comment outside code blanked and every line kept.
pub fn without_comments(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut fence: Option<Fence> = None;
    let mut comment = false;
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let open = OPEN.get_or_init(|| jsre::must(r"^ {0,3}<!--", false));
    for line in lines {
        if comment {
            out.push(String::new());
            comment = !line.contains("-->");
            continue;
        }
        let marker = fence_marker(line);
        if fence.is_some() || marker.is_some() {
            match &fence {
                None => fence = marker,
                Some(current) if closes(&marker, current) => fence = None,
                Some(_) => {}
            }
            out.push((*line).to_string());
            continue;
        }
        if open.is_match(line) {
            out.push(String::new());
            let after = line.find("<!--").map_or(0, |i| i + 4);
            comment = !line[after..].contains("-->");
            continue;
        }
        if !line.contains("<!--") {
            out.push((*line).to_string());
            continue;
        }
        out.push(strip_inline_comments(line));
    }
    out
}

/// Up to three non-empty lines from the first, trimmed to the 300-character excerpt bound.
fn snippet(lines: &[String]) -> String {
    let joined: Vec<&str> = lines.iter().take(3).map(|l| crate::errorlog::js_trim(l)).filter(|l| !l.is_empty()).collect();
    slice_units(&joined.join(" "), 300)
}

fn sectionize(kind: &'static str, authority: &'static str, canonical_root: &str, file_path: &str, content: &str, revision: &str) -> Vec<Section> {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    static ROW: OnceLock<Regex> = OnceLock::new();
    static SEPARATOR: OnceLock<Regex> = OnceLock::new();
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    static LOG_HEADING: OnceLock<Regex> = OnceLock::new();
    let heading_re = HEADING.get_or_init(|| jsre::must(r"^(#{1,6})\s+(.+?)\s*#*\s*$", false));
    let row_re = ROW.get_or_init(|| jsre::must(r"^\|\s*`?([A-Za-z_][A-Za-z0-9_@.:]*)`?\s*\|", false));
    let separator_re = SEPARATOR.get_or_init(|| jsre::must(r"^\|\s*:?-{3,}", false));
    let anchor_re = ANCHOR.get_or_init(|| jsre::must(r"<a\b[^>]*></a>", false));
    let log_re = LOG_HEADING.get_or_init(|| jsre::must(r"^[A-Za-z_][A-Za-z0-9_.:-]*$", false));
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let raw: Vec<&str> = stripped.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    let is_markdown = file_path.to_lowercase().ends_with(".md");
    let lines: Vec<String> = if is_markdown { without_comments(&raw) } else { raw.iter().map(|l| (*l).to_string()).collect() };
    let slashes = file_path.replace('\\', "/");
    let root_slashes = canonical_root.replace('\\', "/");
    let relative = slashes.strip_prefix(&format!("{}/", root_slashes.trim_end_matches('/'))).unwrap_or(&slashes).to_string();
    let file_name = relative.rsplit('/').next().unwrap_or("");
    let mut title = file_name.to_string();
    let lower = title.to_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".log") {
        title.truncate(title.len() - if lower.ends_with(".md") { 3 } else { 4 });
    }
    let mut title = title.replace('_', " ");
    if let Some(stripped) = title.strip_suffix(" - Hearts of Iron 4 Wiki") {
        title = stripped.to_string();
    }
    let mut headings: Vec<(String, usize)> = Vec::new();
    let mut rows: Vec<(String, usize)> = Vec::new();
    let mut fence: Option<Fence> = None;
    let is_log = kind == "script_doc" && file_path.to_lowercase().ends_with(".log");
    for (index, line) in lines.iter().enumerate() {
        let marker = fence_marker(line);
        if fence.is_none() && marker.is_some() {
            fence = marker;
            continue;
        }
        if let Some(current) = &fence {
            if closes(&marker, current) {
                fence = None;
            }
            continue;
        }
        if let Some(row) = row_re.captures(line) {
            let next = lines.get(index + 1).map_or("", String::as_str);
            if !separator_re.is_match(next) {
                rows.push((row[1].to_string(), index));
            }
        }
        if let Some(found) = heading_re.captures(line) {
            let heading = anchor_re.replace_all(&found[2], "");
            headings.push((crate::errorlog::js_trim(&heading).to_string(), index));
        } else if is_log && log_re.is_match(crate::errorlog::js_trim(line)) && !line.chars().next().is_some_and(reader::is_js_space) {
            let next = lines.get(index + 1).map_or("", String::as_str);
            if next.chars().next().is_some_and(reader::is_js_space) && next.chars().any(|c| !reader::is_js_space(c)) {
                headings.push((crate::errorlog::js_trim(line).to_string(), index));
            }
        }
    }
    if headings.first().is_none_or(|(_, start)| *start > 0) {
        headings.insert(0, (title.clone(), 0));
    }
    let section = |heading: &str, start: usize, end: usize| -> Section {
        let section_lines: Vec<String> = lines[start.min(lines.len())..end.min(lines.len())].to_vec();
        let id = sha256_hex(format!("{kind}\0{relative}\0{}\0{heading}", start + 1).as_bytes());
        Section {
            id,
            revision: revision.to_string(),
            source: kind,
            title: title.clone(),
            heading: slice_units(heading, 512),
            path: file_path.to_string(),
            start_line: start + 1,
            end_line: end,
            excerpt: snippet(&section_lines),
            authority,
            lines: section_lines,
        }
    };
    let mut sections: Vec<Section> = Vec::new();
    for (i, (heading, start)) in headings.iter().enumerate() {
        let end = headings.get(i + 1).map_or(lines.len(), |(_, next)| *next);
        sections.push(section(heading, *start, end));
    }
    for (heading, start) in &rows {
        sections.push(section(heading, *start, start + 1));
    }
    sections
}

/// The sections of one documentation file, kept between calls while the file does not change, with
/// what they depend on beside its bytes.
struct KeptDoc {
    root: String,
    path: String,
    bytes: u64,
    sections: Result<Vec<Section>, ToolError>,
}

fn read_doc(kind: &'static str, authority: &'static str, canonical_root: &str, file_path: &str, content: &[u8]) -> KeptDoc {
    let revision = sha256_hex(content);
    KeptDoc {
        root: canonical_root.to_string(),
        path: file_path.to_string(),
        bytes: content.len() as u64,
        sections: reference_text(content).map(|text| sectionize(kind, authority, canonical_root, file_path, &text, &revision)),
    }
}

fn kept_doc_weight(kept: &KeptDoc) -> usize {
    let section = |s: &Section| {
        let lines: usize = s.lines.iter().map(|line| size_of::<String>() + line.len()).sum();
        size_of::<Section>() + s.id.len() + s.revision.len() + s.title.len() + s.heading.len() + s.path.len() + s.excerpt.len() + lines
    };
    let sections: usize = kept.sections.iter().flatten().map(section).sum();
    size_of::<KeptDoc>() + kept.root.len() + kept.path.len() + sections
}

/// One case-insensitive glob over root-relative paths: literal segments, `*` and `**`.
fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    fn walk(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.split_first() {
            None => path.is_empty(),
            Some((&"**", rest)) => {
                if rest.is_empty() {
                    return !path.is_empty() && path.iter().all(|p| !p.starts_with('.'));
                }
                (0..=path.len()).any(|skip| path[..skip].iter().all(|p| !p.starts_with('.')) && walk(rest, &path[skip..]))
            }
            Some((segment, rest)) => path.split_first().is_some_and(|(name, tail)| segment_matches(segment, name) && walk(rest, tail)),
        }
    }
    walk(&pattern, &path)
}

fn segment_matches(segment: &str, name: &str) -> bool {
    let lowered_name: Vec<char> = name.to_lowercase().chars().collect();
    let lowered_segment: Vec<char> = segment.to_lowercase().chars().collect();
    if !segment.contains('*') && !segment.contains('?') {
        return lowered_segment == lowered_name;
    }
    if name.starts_with('.') && !segment.starts_with('.') {
        return false;
    }
    fn wild(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => (0..=name.len()).any(|skip| wild(rest, &name[skip..])),
            Some(('?', rest)) => !name.is_empty() && wild(rest, &name[1..]),
            Some((c, rest)) => name.first() == Some(c) && wild(rest, &name[1..]),
        }
    }
    wild(&lowered_segment, &lowered_name)
}

/// Whether a file below `folder` (relative to the root) can match the pattern.
fn may_hold(pattern: &str, folder: &str) -> bool {
    let mut pattern = pattern.split('/');
    for name in folder.split('/') {
        match pattern.next() {
            Some("**") => return true,
            Some(segment) if segment_matches(segment, name) => {}
            _ => return false,
        }
    }
    pattern.next().is_some()
}

/// Every file under `root` that one of the patterns selects, sorted by UTF-16 code units. Symbolic
/// links are never followed.
pub fn glob_files(root: &Path, patterns: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = stack.pop() {
        let Ok(read) = fs::read_dir(&folder) else { continue };
        for entry in read.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if kind.is_dir() {
                // A folder no pattern reaches into, such as the game's `gfx/`, is not walked.
                if (!name.starts_with('.') || patterns.iter().any(|p| p.split('/').any(|s| s.starts_with('.'))))
                    && patterns.iter().any(|p| may_hold(p, &relative))
                {
                    stack.push((entry.path(), relative));
                }
            } else if kind.is_file() && patterns.iter().any(|p| glob_matches(p, &relative)) {
                found.push(relative);
            }
        }
    }
    found.sort_by(|a, b| hoi4_core::canonical::compare_code_units(a, b));
    found
}

/// The sections of one documentation source of the workspace: `game_doc` (the game's own
/// `documentation/` folder and the `common/**/*documentation.md` files) or `script_doc` (a user's
/// folder of script documentation).
pub fn inventory(view: &View, kind: &'static str) -> ToolResult<Inventory> {
    let (root, patterns, authority): (Option<String>, &[&str], &'static str) = match kind {
        "game_doc" => (view.game_root.clone(), &["documentation/**/*.md", "common/**/*documentation.md"], "Installed game documentation"),
        _ => (
            Some(view.script_docs_root.clone().unwrap_or_else(|| format!("{}/script_docs", view.mod_root.trim_end_matches(['/', '\\'])))),
            &["**/*.md", "**/*.log"],
            "User-provided game script documentation",
        ),
    };
    let mut inventory = Inventory::default();
    let Some(root) = root else { return Ok(inventory) };
    let Ok(canonical) = real_path(Path::new(&root)) else { return Ok(inventory) };
    let canonical_text = canonical.to_string_lossy().to_string();
    // The authority root of the game documentation is the game folder itself; a script documentation
    // folder must stay inside its configured folder or the mod.
    let authority_root = match kind {
        "game_doc" => root.clone(),
        _ => view.script_docs_root.clone().unwrap_or_else(|| view.mod_root.clone()),
    };
    if !crate::paths::below(&authority_root, &crate::paths::resolve(&canonical_text, "."))
        && crate::paths::resolve(&authority_root, ".") != crate::paths::resolve(&canonical_text, ".")
    {
        return Err(ToolError::new("REFERENCE_ROOT_ESCAPE", "Reference root resolves outside its configured workspace"));
    }
    let names = glob_files(&canonical, patterns);
    let mut bytes = 0u64;
    for name in &names {
        if inventory.files >= MAX_FILES || inventory.sections.len() >= MAX_SECTIONS {
            inventory.skipped += 1;
            continue;
        }
        let file = canonical.join(name);
        let Ok(real) = real_path(&file) else { continue };
        let Ok(metadata) = fs::metadata(&real) else { continue };
        if !crate::paths::below(&canonical_text, &crate::paths::resolve(&real.to_string_lossy(), ".")) {
            inventory.skipped += 1;
            continue;
        }
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES || bytes + metadata.len() > MAX_TOTAL_BYTES || inventory.files >= MAX_FILES {
            inventory.skipped += 1;
            continue;
        }
        bytes += metadata.len();
        inventory.files += 1;
        let changed = || ToolError::new("REFERENCE_SOURCE_CHANGED", "Reference changed while it was being read; retry the request");
        let path_text = real.to_string_lossy().to_string();
        let read = |content: Vec<u8>| read_doc(kind, authority, &canonical_text, &path_text, &content);
        let step = if kind == "game_doc" { "health.game_docs" } else { "health.script_docs" };
        let mut kept = source_cache::shared().get(step, &real, kept_doc_weight, read).map_err(|_| changed())?;
        if kept.root != canonical_text || kept.path != path_text {
            // The same file under another root has other ids.
            kept = Arc::new(read(fs::read(&real).map_err(|_| changed())?));
        }
        if kept.bytes != metadata.len() {
            return Err(changed());
        }
        let sections = kept.sections.clone()?;
        let room = MAX_SECTIONS - inventory.sections.len();
        if sections.len() > room {
            inventory.skipped += 1;
        }
        inventory.sections.extend(sections.into_iter().take(room));
    }
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_blanked_outside_code() {
        let lines = ["# Title", "<!-- hidden", "still hidden -->", "text `<!-- keep -->` <!-- drop --> end", "```", "<!-- code -->", "```"];
        let out = without_comments(&lines);
        assert_eq!(out[1], "");
        assert_eq!(out[2], "");
        assert_eq!(out[3], "text `<!-- keep -->`  end");
        assert_eq!(out[5], "<!-- code -->");
    }

    #[test]
    fn sections_follow_headings_and_table_rows() {
        let text = "intro\n## add_stability\nAdds stability.\n| name | x |\n|---|---|\n| set_flag | y |\n";
        let sections = sectionize("game_doc", "a", "/g", "/g/documentation/effects_documentation.md", text, "r");
        let headings: Vec<&str> = sections.iter().map(|s| s.heading.as_str()).collect();
        assert_eq!(headings, ["effects documentation", "add_stability", "set_flag"]);
        assert_eq!(sections[1].start_line, 2);
        // The line break at the end opens a seventh, empty line, as in TypeScript.
        assert_eq!(sections[1].end_line, 7);
    }

    #[test]
    fn a_folder_no_pattern_reaches_into_is_skipped() {
        assert!(may_hold("common/**/*documentation.md", "common/a/b"));
        assert!(may_hold("documentation/**/*.md", "Documentation"));
        assert!(may_hold("**/*.md", "gfx"));
        assert!(may_hold("events/**/*.txt", "events/x"));
        assert!(!may_hold("documentation/**/*.md", "gfx"));
        assert!(!may_hold("interface/credits.txt", "interface/x"));
    }

    #[test]
    fn globs_match_without_case() {
        assert!(glob_matches("documentation/**/*.md", "documentation/Effects_Documentation.MD"));
        assert!(glob_matches("common/**/*documentation.md", "common/a/b/_documentation.md"));
        assert!(!glob_matches("documentation/**/*.md", "documentation/.hidden/x.md"));
    }
}
