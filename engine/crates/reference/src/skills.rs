//! `hoi4.skill`: the skills HOI4 Agentic Setup installed in a mod, served with the drift rule of
//! its lock.
//!
//! Adapted from `src/hoi4_agent_tools/reference/skills.ts` and `schemas/skill.ts`. Setup's lock
//! records the kit revision and the hash of every installed file, so a file whose bytes differ is
//! reported as edited and not served unless the caller accepts local edits. A mod without a lock
//! gets its installed skills marked unpinned.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use serde_json::{Map, Value, json};

use crate::hse;
use crate::paths::{canonical, relative};
use crate::util::{
    ToolError, ToolOutcome, arg_bool, arg_str, arg_u64, arguments, envelope, locale_compare_en, set_check, sha256_hex, truncate_utf16, utf16_len, workspace_of,
};

pub const SETUP_LOCK_PATH: &str = ".hoi4-mod-setup/install.lock.json";
const LOCK_BYTES: u64 = 8 * 1024 * 1024;
const SKILL_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Setup installs one copy per client; the agent-neutral copy wins.
const SKILL_ROOTS: [&str; 2] = [".agents/skills", ".claude/skills"];
const FILES_PER_SKILL: usize = 64;
/// The most text one call returns; a longer file continues from nextOffset.
pub const SKILL_TEXT_BYTES: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SkillState {
    Pinned,
    Edited,
    Missing,
    Unpinned,
}

impl SkillState {
    fn as_str(self) -> &'static str {
        match self {
            SkillState::Pinned => "pinned",
            SkillState::Edited => "edited",
            SkillState::Missing => "missing",
            SkillState::Unpinned => "unpinned",
        }
    }
}

#[derive(Clone, Debug)]
struct SkillFile {
    file: String,
    path: String,
    pinned_sha256: Option<String>,
}

struct Inventory {
    kit: Option<Value>,
    skills: BTreeMap<String, Vec<SkillFile>>,
}

/// `/^[a-z0-9][a-z0-9._-]{0,63}$/`.
pub fn skill_name_ok(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(b))
}

/// `/^(?!.*(?:^|\/)\.\.?(?:\/|$))[A-Za-z0-9._/-]{1,200}$/`.
pub fn skill_file_ok(file: &str) -> bool {
    (1..=200).contains(&file.len())
        && file.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !file.split('/').any(|segment| segment == "." || segment == "..")
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn invalid_lock(message: String) -> ToolError {
    ToolError::new("SKILL_LOCK_INVALID", message)
}

fn read_lock(mod_root: &Path) -> Result<Option<Value>, ToolError> {
    let lock_path = mod_root.join(SETUP_LOCK_PATH);
    let Ok(info) = std::fs::symlink_metadata(&lock_path) else { return Ok(None) };
    if !info.is_file() {
        return Ok(None);
    }
    if info.len() > LOCK_BYTES {
        return Err(invalid_lock(format!("{SETUP_LOCK_PATH} is larger than 8 MB")));
    }
    let Ok(bytes) = std::fs::read(&lock_path) else { return Ok(None) };
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| invalid_lock(format!("{SETUP_LOCK_PATH} is not valid JSON")))?;
    let source = &parsed["source"];
    let valid = parsed.is_object()
        && source["repository"].is_string()
        && source["revision"].is_string()
        && source["manifest_sha256"].as_str().is_some_and(is_hex64)
        && parsed["files"].is_array();
    if !valid {
        return Err(invalid_lock(format!("{SETUP_LOCK_PATH} lacks the source revision, manifest hash or file list")));
    }
    Ok(Some(parsed))
}

/// `locate`: the root, skill name and file a lock path names.
fn locate(lock_path: &str) -> Option<(&'static str, String, String)> {
    for root in SKILL_ROOTS {
        let Some(rest) = lock_path.strip_prefix(root).and_then(|rest| rest.strip_prefix('/')) else { continue };
        let slash = rest.find('/')?;
        let (name, file) = (&rest[..slash], &rest[slash + 1..]);
        if skill_name_ok(name) && skill_file_ok(file) {
            return Some((root, name.to_owned(), file.to_owned()));
        }
    }
    None
}

type ByRoot = BTreeMap<&'static str, BTreeMap<String, Vec<SkillFile>>>;

/// Every skill once, taken from the first root in `SKILL_ROOTS` that has it.
fn merged(by_root: ByRoot) -> BTreeMap<String, Vec<SkillFile>> {
    let mut skills: BTreeMap<String, Vec<SkillFile>> = BTreeMap::new();
    for root in SKILL_ROOTS {
        for (name, files) in by_root.get(root).into_iter().flatten() {
            if !skills.contains_key(name) && files.iter().any(|entry| entry.file == "SKILL.md") {
                skills.insert(name.clone(), files.clone());
            }
        }
    }
    skills
}

fn locked_inventory(lock: &Value) -> Inventory {
    let mut by_root: ByRoot = BTreeMap::new();
    for raw in lock["files"].as_array().into_iter().flatten() {
        let (Some(path), Some(sha)) = (raw["path"].as_str(), raw["installed_sha256"].as_str()) else { continue };
        if !is_hex64(sha) {
            continue;
        }
        let Some((root, name, file)) = locate(path) else { continue };
        let files = by_root.entry(root).or_default().entry(name).or_default();
        if files.len() < FILES_PER_SKILL {
            files.push(SkillFile { file, path: path.to_owned(), pinned_sha256: Some(sha.to_owned()) });
        }
    }
    let source = &lock["source"];
    let kit = json!({
        "repository": truncate_utf16(source["repository"].as_str().unwrap_or(""), 200),
        "revision": truncate_utf16(source["revision"].as_str().unwrap_or(""), 64),
        "release": source["release"].as_str().map(|release| truncate_utf16(release, 64)),
        "manifestSha256": source["manifest_sha256"],
    });
    Inventory { kit: Some(kit), skills: merged(by_root) }
}

fn files_below(directory: &Path, prefix: &str, depth: usize) -> Vec<String> {
    if depth > 3 {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = format!("{prefix}{name}");
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_file() {
            found.push(relative);
        } else if file_type.is_dir() {
            found.extend(files_below(&entry.path(), &format!("{relative}/"), depth + 1));
        }
    }
    found
}

fn installed_inventory(mod_root: &Path) -> Inventory {
    let mut by_root: ByRoot = BTreeMap::new();
    for root in SKILL_ROOTS {
        let Ok(entries) = std::fs::read_dir(mod_root.join(root)) else { continue };
        let names: Vec<String> = entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        let skills = by_root.entry(root).or_default();
        for name in names.into_iter().filter(|candidate| skill_name_ok(candidate)) {
            let mut files: Vec<String> = files_below(&mod_root.join(root).join(&name), "", 0).into_iter().filter(|file| skill_file_ok(file)).collect();
            files.sort_by(|a, b| match (a == "SKILL.md", b == "SKILL.md") {
                (true, _) => std::cmp::Ordering::Less,
                (_, true) => std::cmp::Ordering::Greater,
                _ => locale_compare_en(a, b),
            });
            files.truncate(FILES_PER_SKILL);
            if !files.iter().any(|file| file == "SKILL.md") {
                continue;
            }
            skills.insert(name.clone(), files.into_iter().map(|file| SkillFile { path: format!("{root}/{name}/{file}"), file, pinned_sha256: None }).collect());
        }
    }
    Inventory { kit: None, skills: merged(by_root) }
}

fn read_inventory(mod_root: &Path) -> Result<Inventory, ToolError> {
    Ok(match read_lock(mod_root)? {
        Some(lock) => locked_inventory(&lock),
        None => installed_inventory(mod_root),
    })
}

struct ReadFile {
    state: SkillState,
    bytes: Option<Vec<u8>>,
    sha256: Option<String>,
}

fn read_skill_file(mod_root: &Path, entry: &SkillFile) -> Result<ReadFile, ToolError> {
    let missing = ReadFile { state: SkillState::Missing, bytes: None, sha256: None };
    let absolute: PathBuf = entry.path.split('/').fold(mod_root.to_path_buf(), |path, part| path.join(part));
    let (Ok(real), Ok(root)) = (canonical(&absolute), canonical(mod_root)) else { return Ok(missing) };
    // A link could point outside the mod, so the real path must stay inside it.
    let rel = relative(&root, &real);
    if rel.starts_with("..") || Path::new(&rel).is_absolute() {
        return Err(ToolError::new("SKILL_PATH_OUTSIDE_MOD", format!("{} resolves outside the mod", entry.path)));
    }
    let Ok(info) = std::fs::symlink_metadata(&real) else { return Ok(missing) };
    if !info.is_file() || info.len() > SKILL_FILE_BYTES {
        return Ok(missing);
    }
    let Ok(bytes) = std::fs::read(&real) else { return Ok(missing) };
    let sha256 = sha256_hex(&bytes);
    let state = match &entry.pinned_sha256 {
        None => SkillState::Unpinned,
        Some(pinned) if *pinned == sha256 => SkillState::Pinned,
        Some(_) => SkillState::Edited,
    };
    Ok(ReadFile { state, bytes: Some(bytes), sha256: Some(sha256) })
}

fn frontmatter_description(mod_root: &Path, entry: &SkillFile) -> Result<String, ToolError> {
    let read = read_skill_file(mod_root, entry)?;
    let Some(bytes) = read.bytes else { return Ok(String::new()) };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
    // `/^---\r?\n[\s\S]*?^description:\s*(.+?)\s*$/mu`
    let body = match head.strip_prefix("---\r\n").or_else(|| head.strip_prefix("---\n")) {
        Some(body) => body,
        None => return Ok(String::new()),
    };
    let is_break = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let mut line_start = 0;
    let mut text = String::new();
    loop {
        if body[line_start..].starts_with("description:") {
            let rest = body[line_start + "description:".len()..].trim_start_matches(crate::util::is_js_space);
            let first_line: &str = rest.split(is_break).next().unwrap_or("");
            let captured = crate::util::js_trim_end(first_line);
            if !captured.is_empty() {
                text = captured.to_owned();
                break;
            }
        }
        match body[line_start..].find(is_break) {
            Some(position) => {
                let c = body[line_start + position..].chars().next().expect("a character");
                let mut next = line_start + position + c.len_utf8();
                if c == '\r' && body[next..].starts_with('\n') {
                    next += 1;
                }
                line_start = next;
            }
            None => break,
        }
    }
    let text = text.strip_prefix(['"', '\'']).unwrap_or(&text).to_owned();
    let text = text.strip_suffix(['"', '\'']).unwrap_or(&text).to_owned();
    Ok(if utf16_len(&text) > 300 { format!("{}...", truncate_utf16(&text, 297)) } else { text })
}

fn worst(states: &[SkillState]) -> SkillState {
    for state in [SkillState::Missing, SkillState::Edited, SkillState::Unpinned] {
        if states.contains(&state) {
            return state;
        }
    }
    SkillState::Pinned
}

/// The end of one page: at most `SKILL_TEXT_BYTES`, cut after a line break when one fits.
fn page_end(bytes: &[u8], offset: usize) -> usize {
    let limit = offset + SKILL_TEXT_BYTES;
    if limit >= bytes.len() {
        return bytes.len();
    }
    if let Some(newline) = bytes[..limit].iter().rposition(|b| *b == 0x0a)
        && newline >= offset
    {
        return newline + 1;
    }
    // No line break in the page: back off to the start of a UTF-8 character.
    let mut end = limit;
    while end > offset && (bytes[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    end
}

fn list_skills(mod_root: &Path) -> Result<Value, ToolError> {
    let inventory = read_inventory(mod_root)?;
    let mut entries: Vec<(&String, &Vec<SkillFile>)> = inventory.skills.iter().collect();
    entries.sort_by(|a, b| locale_compare_en(a.0, b.0));
    let mut skills = Vec::new();
    let mut drifted = 0;
    for (name, files) in entries {
        let mut states = Vec::new();
        for entry in files {
            states.push(read_skill_file(mod_root, entry)?.state);
        }
        let state = worst(&states);
        if matches!(state, SkillState::Edited | SkillState::Missing) {
            drifted += 1;
        }
        let description = match files.iter().find(|entry| entry.file == "SKILL.md") {
            None => String::new(),
            Some(main) => frontmatter_description(mod_root, main)?,
        };
        skills.push(json!({ "name": name, "description": description, "files": files.len(), "state": state.as_str() }));
    }
    // Shipped with the server and listed for a mod that uses the extender; always loadable by name.
    if !inventory.skills.contains_key(hse::SKILL_NAME) && hse::uses_extender(mod_root) {
        let description = "What HOI4 Script Extender can do: exact script lines, limits, proof and fallback. Shipped with this server.";
        skills.insert(0, json!({ "name": hse::SKILL_NAME, "description": description, "files": 1, "state": "shipped" }));
    }
    skills.truncate(128);
    Ok(json!({ "kit": inventory.kit, "skills": skills, "drifted": drifted }))
}

fn load_skill(mod_root: &Path, name: &str, file: &str, offset: usize, accept_local_edits: bool) -> Result<Value, ToolError> {
    let inventory = read_inventory(mod_root)?;
    let files = inventory.skills.get(name);
    if files.is_none() && name == hse::SKILL_NAME && file == "SKILL.md" {
        return Ok(json!({ "kit": inventory.kit, "skill": shipped_skill(offset)?, "drifted": 0 }));
    }
    let Some(files) = files else {
        return Err(
            ToolError::new("SKILL_NOT_FOUND", format!("The mod has no skill named {name}; call hoi4.skill without a name to list them")).with("name", name)
        );
    };
    let Some(entry) = files.iter().find(|candidate| candidate.file == file) else {
        let listed: Vec<&String> = files.iter().map(|candidate| &candidate.file).take(32).collect();
        return Err(ToolError::new("SKILL_FILE_NOT_FOUND", format!("The skill {name} has no file {file}")).with("name", name).with("files", json!(listed)));
    };
    let read = read_skill_file(mod_root, entry)?;
    let Some(bytes) = read.bytes else {
        return Err(ToolError::new(
            "SKILL_FILE_MISSING",
            format!("The Setup lock names {}, but the file is not in the mod; rerun HOI4 Agentic Setup to restore it", entry.path),
        )
        .with("path", entry.path.clone()));
    };
    let sha256 = read.sha256.clone().unwrap_or_default();
    let revision = inventory.kit.as_ref().and_then(|kit| kit["revision"].as_str()).unwrap_or("");
    if read.state == SkillState::Edited && !accept_local_edits {
        return Err(ToolError::new(
            "SKILL_TEXT_DRIFTED",
            format!(
                "{} differs from the kit revision {revision} the mod pins (sha256 {sha256} instead of {}); rerun HOI4 Agentic Setup to restore it, or pass acceptLocalEdits to read the edited text",
                entry.path,
                entry.pinned_sha256.as_deref().unwrap_or("")
            ),
        )
        .with("path", entry.path.clone())
        .with("sha256", sha256.clone())
        .with("pinnedSha256", entry.pinned_sha256.clone()));
    }
    if offset > bytes.len() {
        return Err(ToolError::new("SKILL_OFFSET_INVALID", format!("offset {offset} is past the end of {} ({} bytes)", entry.path, bytes.len())));
    }
    let end = page_end(&bytes, offset);
    let other_files: Vec<&String> = files.iter().map(|candidate| &candidate.file).filter(|candidate| **candidate != entry.file).take(64).collect();
    Ok(json!({
        "kit": inventory.kit,
        "skill": {
            "name": name,
            "file": entry.file,
            "path": entry.path,
            "state": read.state.as_str(),
            "sha256": sha256,
            "pinnedSha256": entry.pinned_sha256,
            "bytes": bytes.len(),
            "offset": offset,
            "nextOffset": if end < bytes.len() { Value::from(end) } else { Value::Null },
            "text": String::from_utf8_lossy(&bytes[offset..end]),
            "otherFiles": other_files,
        },
        "drifted": if read.state == SkillState::Edited { 1 } else { 0 },
    }))
}

fn shipped_skill(offset: usize) -> Result<Value, ToolError> {
    let bytes = hse::document().as_bytes();
    if offset > bytes.len() {
        return Err(ToolError::new("SKILL_OFFSET_INVALID", format!("offset {offset} is past the end of the skill")));
    }
    let end = page_end(bytes, offset);
    Ok(json!({
        "name": hse::SKILL_NAME,
        "file": "SKILL.md",
        "path": "SKILL.md",
        "state": "shipped",
        "sha256": sha256_hex(bytes),
        "pinnedSha256": null,
        "bytes": bytes.len(),
        "offset": offset,
        "nextOffset": if end < bytes.len() { Value::from(end) } else { Value::Null },
        "text": String::from_utf8_lossy(&bytes[offset..end]),
        "otherFiles": [],
    }))
}

/// The whole text of one skill file for a resource read, with the same drift rule.
pub fn read_skill_text(mod_root: &Path, name: &str, file: &str) -> Result<(String, String, SkillState, Option<Value>), ToolError> {
    let inventory = read_inventory(mod_root)?;
    let Some(entry) = inventory.skills.get(name).and_then(|files| files.iter().find(|candidate| candidate.file == file)) else {
        return Err(ToolError::new("SKILL_NOT_FOUND", format!("The mod has no skill file {name}/{file}")));
    };
    let read = read_skill_file(mod_root, entry)?;
    let Some(bytes) = read.bytes else {
        return Err(ToolError::new("SKILL_FILE_MISSING", format!("{} is not in the mod", entry.path)));
    };
    if read.state == SkillState::Edited {
        return Err(ToolError::new(
            "SKILL_TEXT_DRIFTED",
            format!("{} differs from the kit revision the mod pins; read it with hoi4.skill and acceptLocalEdits", entry.path),
        ));
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), read.sha256.unwrap_or_default(), read.state, inventory.kit))
}

/// Skill names the mod has, for resource listing.
pub fn skill_names(mod_root: &Path) -> Result<Vec<String>, ToolError> {
    Ok(read_inventory(mod_root)?.skills.into_keys().collect())
}

fn mod_root_of(workspace: &ToolWorkspace) -> PathBuf {
    PathBuf::from(&workspace.mod_root)
}

pub fn skill_tool(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let mod_root = mod_root_of(workspace);
    let data = match arg_str(args, "name") {
        None => list_skills(&mod_root)?,
        Some(name) => load_skill(
            &mod_root,
            name,
            arg_str(args, "file").unwrap_or("SKILL.md"),
            arg_u64(args, "offset", 0) as usize,
            arg_bool(args, "acceptLocalEdits", false),
        )?,
    };
    let listed = data.get("skill").is_none();
    let drifted = data["drifted"].as_u64().unwrap_or(0);
    let message = match data["kit"].as_object() {
        None => "The mod has no HOI4 Agentic Setup lock, so the skills are served unpinned".to_owned(),
        Some(kit) if drifted == 0 => format!("Every served file matches kit revision {}", kit["revision"].as_str().unwrap_or("")),
        Some(kit) => format!("{drifted} skills differ from kit revision {}", kit["revision"].as_str().unwrap_or("")),
    };
    let mut result: Map<String, Value> = envelope(&workspace.id, data);
    result.insert("code".into(), json!(if listed { "SKILLS_LISTED" } else { "SKILL_LOADED" }));
    set_check(&mut result, "skill-pinned", drifted == 0, &message);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    #[test]
    fn names_and_files_follow_the_schema_patterns() {
        assert!(skill_name_ok("hoi4-events"));
        assert!(!skill_name_ok("Upper"));
        assert!(!skill_name_ok(""));
        assert!(skill_file_ok("references/events.md"));
        assert!(!skill_file_ok("../x"));
        assert!(!skill_file_ok("a/./b"));
        assert!(!skill_file_ok("a b"));
    }

    #[test]
    fn an_unlocked_mod_serves_installed_skills_as_unpinned() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".agents/skills/events/SKILL.md", "---\nname: events\ndescription: \"Writes events\"\n---\nbody\n");
        write(dir.path(), ".agents/skills/events/references/a.md", "ref");
        let listed = list_skills(dir.path()).unwrap();
        assert_eq!(listed["kit"], Value::Null);
        assert_eq!(listed["skills"][0]["name"], "events");
        assert_eq!(listed["skills"][0]["description"], "Writes events");
        assert_eq!(listed["skills"][0]["state"], "unpinned");
        assert_eq!(listed["skills"][0]["files"], 2);
        let loaded = load_skill(dir.path(), "events", "SKILL.md", 0, false).unwrap();
        assert_eq!(loaded["skill"]["otherFiles"], json!(["references/a.md"]));
        assert_eq!(load_skill(dir.path(), "nope", "SKILL.md", 0, false).unwrap_err().code, "SKILL_NOT_FOUND");
        assert_eq!(load_skill(dir.path(), "events", "x.md", 0, false).unwrap_err().code, "SKILL_FILE_NOT_FOUND");
        assert_eq!(load_skill(dir.path(), "events", "SKILL.md", 9999, false).unwrap_err().code, "SKILL_OFFSET_INVALID");
    }

    #[test]
    fn a_locked_file_that_differs_is_drifted_until_local_edits_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".agents/skills/events/SKILL.md", "edited text");
        let lock = json!({
            "source": { "repository": "r/kit", "revision": "abc", "manifest_sha256": "0".repeat(64) },
            "files": [{ "path": ".agents/skills/events/SKILL.md", "installed_sha256": "1".repeat(64) }]
        });
        write(dir.path(), SETUP_LOCK_PATH, &lock.to_string());
        assert_eq!(list_skills(dir.path()).unwrap()["drifted"], 1);
        assert_eq!(load_skill(dir.path(), "events", "SKILL.md", 0, false).unwrap_err().code, "SKILL_TEXT_DRIFTED");
        let accepted = load_skill(dir.path(), "events", "SKILL.md", 0, true).unwrap();
        assert_eq!(accepted["skill"]["state"], "edited");
        assert_eq!(accepted["drifted"], 1);
        write(dir.path(), SETUP_LOCK_PATH, "not json");
        assert_eq!(list_skills(dir.path()).unwrap_err().code, "SKILL_LOCK_INVALID");
    }

    #[test]
    fn a_long_file_pages_at_a_line_break() {
        let mut text = String::new();
        while text.len() < SKILL_TEXT_BYTES + 500 {
            text.push_str("a line of text\n");
        }
        let end = page_end(text.as_bytes(), 0);
        assert!(end <= SKILL_TEXT_BYTES);
        assert_eq!(text.as_bytes()[end - 1], b'\n');
    }
}
