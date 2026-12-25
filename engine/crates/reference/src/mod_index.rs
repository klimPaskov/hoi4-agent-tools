//! `hoi4.mod_index`: a compact map of what a mod defines, and the next free numbered identifier
//! for a prefix. The symbol index comes from the `hoi4-engine` library.
//!
//! Adapted from `src/hoi4_agent_tools/reference/mod-index.ts` (`modIndex`, `runModIndex`) and
//! `readModDescriptor` in `src/hoi4_agent_tools/core/workspace.ts`.

use std::path::Path;

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use hoi4_syntax::{Document, Item, Value as Syntax};
use serde_json::{Map, Value, json};

use crate::scan::{SOURCE_ROOT_KINDS, engine_request};
use crate::util::{ToolError, ToolOutcome, arg_str, arguments, envelope, locale_compare_en, truncate_utf16, workspace_of};

// An overview answers inline in about 8 KB (issue 66): the busiest namespaces and folders, with a
// prefix filter for the rest.
const MAX_NAMESPACES: usize = 50;
const MAX_FILTERED_NAMESPACES: usize = 100;
const MAX_FOLDERS: usize = 25;
const MAX_DESCRIPTOR_BYTES: u64 = 64 * 1024;

/// Asks the engine for one mode over the given root kinds.
fn run(workspace: &ToolWorkspace, mode: &str, root_kinds: &[&str], kind: Option<&str>, prefix: Option<&str>) -> Result<Value, ToolError> {
    let mut request = engine_request(workspace, hoi4_engine::mod_index::REQUEST_SCHEMA, root_kinds, None);
    request.insert("mode".into(), json!(mode));
    if let Some(kind) = kind {
        request.insert("kind".into(), json!(kind));
    }
    if let Some(prefix) = prefix {
        request.insert("prefix".into(), json!(prefix));
    }
    let (text, code) = hoi4_engine::mod_index::respond_json(&Value::Object(request).to_string());
    let answer: Value =
        serde_json::from_str(&text).map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine answered out of shape: {error}")))?;
    if code != 0 {
        let error = &answer["error"];
        return Err(ToolError::new(error["code"].as_str().unwrap_or("ENGINE_UNAVAILABLE"), error["message"].as_str().unwrap_or("invalid request")));
    }
    Ok(answer)
}

/// `readModDescriptor`: the `descriptor.mod` metadata of a mod, or `None` when it is absent or unreadable.
pub fn read_mod_descriptor(root: &Path) -> Option<Value> {
    let path = root.join("descriptor.mod");
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_DESCRIPTOR_BYTES {
        return None;
    }
    let document = Document::parse(std::fs::read(&path).ok()?);
    let mut result = Map::new();
    let (mut tags, mut dependencies, mut replace_paths) = (Vec::new(), Vec::new(), Vec::new());
    let text = |value: &str| truncate_utf16(value, 256);
    for entry in document.root.entries() {
        let key = document.key(entry).to_lowercase();
        match &entry.value {
            Syntax::Scalar(token) => {
                let value = text(&document.text(*token));
                match key.as_str() {
                    "name" => {
                        result.insert("name".into(), json!(value));
                    }
                    "version" => {
                        result.insert("version".into(), json!(value));
                    }
                    "supported_version" => {
                        result.insert("supportedVersion".into(), json!(value));
                    }
                    "remote_file_id" => {
                        result.insert("remoteFileId".into(), json!(value));
                    }
                    "replace_path" if replace_paths.len() < 64 => replace_paths.push(value),
                    _ => {}
                }
            }
            Syntax::Block(block) | Syntax::Tagged { block, .. } => {
                let list = match key.as_str() {
                    "tags" => &mut tags,
                    "dependencies" => &mut dependencies,
                    _ => continue,
                };
                for item in &block.items {
                    if let Item::Value(Syntax::Scalar(token)) = item
                        && list.len() < 64
                    {
                        list.push(text(&document.text(*token)));
                    }
                }
            }
            Syntax::Missing => {}
        }
    }
    result.insert("tags".into(), json!(tags));
    result.insert("dependencies".into(), json!(dependencies));
    result.insert("replacePaths".into(), json!(replace_paths));
    Some(Value::Object(result))
}

fn sorted_by<T>(mut items: Vec<T>, compare: impl FnMut(&T, &T) -> std::cmp::Ordering) -> Vec<T> {
    items.sort_by(compare);
    items
}

/// `hoi4.mod_index`.
pub fn mod_index(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let mode = arg_str(args, "mode").unwrap_or("overview");
    if mode == "next_id" {
        let kind = arg_str(args, "kind").unwrap_or("event");
        let prefix = match (arg_str(args, "prefix"), arg_str(args, "namespace")) {
            (Some(prefix), _) => prefix.to_owned(),
            (None, Some(namespace)) => format!("{}.", namespace.strip_suffix('.').unwrap_or(namespace)),
            (None, None) => return Err(ToolError::new("MOD_INDEX_PREFIX_REQUIRED", "next_id needs prefix or namespace")),
        };
        // Every layer: a new identifier must not collide with game or dependency definitions.
        let answer = run(workspace, "next_id", &SOURCE_ROOT_KINDS, Some(kind), Some(&prefix))?;
        let used = answer["next"]["used"].as_u64().unwrap_or(0);
        let highest = answer["next"]["highest"].as_u64();
        let first_gap = answer["next"]["firstGap"].as_u64();
        let mut next = Map::new();
        next.insert("kind".into(), json!(kind));
        next.insert("prefix".into(), json!(prefix));
        next.insert("used".into(), json!(used));
        if let Some(highest) = highest {
            next.insert("highest".into(), json!(highest));
        }
        next.insert("nextId".into(), json!(format!("{prefix}{}", highest.unwrap_or(0) + 1)));
        if let Some(gap) = first_gap {
            next.insert("firstGapId".into(), json!(format!("{prefix}{gap}")));
        }
        let complete = answer["complete"].as_bool().unwrap_or(false);
        let data = json!({ "mode": "next_id", "complete": complete, "next": next });
        return Ok(finish(workspace, data, complete));
    }
    let layer = arg_str(args, "layer").unwrap_or("mod");
    let kinds: &[&str] = if layer == "mod" { &["mod"] } else { &SOURCE_ROOT_KINDS };
    let answer = run(workspace, "overview", kinds, None, None)?;
    // `namespace` or `prefix` narrows the list to the namespaces that start with it.
    let filter = arg_str(args, "prefix").or_else(|| arg_str(args, "namespace"));
    let matching: Vec<&Value> = answer["namespaces"].as_array().map(|list| list.iter().collect()).unwrap_or_default();
    let matching: Vec<&Value> = matching.into_iter().filter(|entry| filter.is_none_or(|f| entry["namespace"].as_str().unwrap_or("").starts_with(f))).collect();
    let by_events = sorted_by(matching.clone(), |left, right| {
        right["events"]
            .as_u64()
            .cmp(&left["events"].as_u64())
            .then_with(|| locale_compare_en(left["namespace"].as_str().unwrap_or(""), right["namespace"].as_str().unwrap_or("")))
    });
    let cap = if filter.is_none() { MAX_NAMESPACES } else { MAX_FILTERED_NAMESPACES };
    let shown = sorted_by(by_events.into_iter().take(cap).collect::<Vec<_>>(), |left, right| {
        locale_compare_en(left["namespace"].as_str().unwrap_or(""), right["namespace"].as_str().unwrap_or(""))
    });
    let mod_root = workspace
        .extra
        .get("roots")
        .and_then(Value::as_array)
        .and_then(|roots| roots.iter().find(|root| root["kind"] == "mod"))
        .and_then(|root| root["path"].as_str())
        .map(std::path::PathBuf::from);
    let descriptor = mod_root.as_deref().and_then(read_mod_descriptor);
    let kinds_sorted = sorted_by(answer["kinds"].as_array().cloned().unwrap_or_default(), |left, right| {
        right["count"]
            .as_u64()
            .cmp(&left["count"].as_u64())
            .then_with(|| locale_compare_en(left["kind"].as_str().unwrap_or(""), right["kind"].as_str().unwrap_or("")))
    });
    let folders_sorted = sorted_by(answer["folders"].as_array().cloned().unwrap_or_default(), |left, right| {
        right["files"]
            .as_u64()
            .cmp(&left["files"].as_u64())
            .then_with(|| locale_compare_en(left["folder"].as_str().unwrap_or(""), right["folder"].as_str().unwrap_or("")))
    });
    let complete = answer["complete"].as_bool().unwrap_or(false);
    let mut data = Map::new();
    data.insert("mode".into(), json!("overview"));
    data.insert("layer".into(), json!(layer));
    data.insert("complete".into(), json!(complete));
    if let Some(descriptor) = descriptor {
        data.insert("descriptor".into(), descriptor);
    }
    data.insert("files".into(), json!(answer["files"].as_u64().unwrap_or(0)));
    data.insert("kinds".into(), Value::Array(kinds_sorted));
    data.insert("folders".into(), Value::Array(folders_sorted.into_iter().take(MAX_FOLDERS).collect()));
    data.insert("omittedNamespaces".into(), json!(matching.len() - shown.len()));
    data.insert("namespaces".into(), Value::Array(shown.into_iter().cloned().collect()));
    Ok(finish(workspace, Value::Object(data), complete))
}

fn finish(workspace: &ToolWorkspace, data: Value, complete: bool) -> Map<String, Value> {
    let mut result = envelope(&workspace.id, data);
    result.insert("code".into(), json!(if complete { "MOD_INDEXED" } else { "MOD_INDEXED_PARTIAL" }));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_descriptor_of_a_mod() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("descriptor.mod"),
            "name=\"Example\"\nversion=\"1.2\"\nsupported_version=\"1.15.*\"\ntags={\n\t\"Balance\"\n\t\"Gameplay\"\n}\nreplace_path=\"events\"\nreplace_path=\"common/ideas\"\ndependencies={ \"Base\" }\n",
        )
        .unwrap();
        let descriptor = read_mod_descriptor(dir.path()).unwrap();
        assert_eq!(descriptor["name"], "Example");
        assert_eq!(descriptor["supportedVersion"], "1.15.*");
        assert_eq!(descriptor["tags"], json!(["Balance", "Gameplay"]));
        assert_eq!(descriptor["replacePaths"], json!(["events", "common/ideas"]));
        assert_eq!(descriptor["dependencies"], json!(["Base"]));
        assert!(read_mod_descriptor(&dir.path().join("missing")).is_none());
    }
}
