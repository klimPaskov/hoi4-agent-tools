//! English localisation keys a map write creates or updates (state names, island names).
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`requireSafeLocalisationDocument`,
//! `safeLocalisationRelativePath`, `escapedLocalisationValue`, `localisationEntryLine`,
//! `appendLocalisationEntry`, `applyEnglishLocalisationPolicy`) and the `localisationByKey`
//! bookkeeping of `MapWorkspaceIndex` in `map/model.ts`, commit `b55a8aad`.

use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader;
use serde_json::{Value, json};

use crate::model::{MapError, MapIndex, normalized_path};
use crate::write::changes::{Changes, normalize_relative};
use crate::write::source::{Encoding, detect_encoding, detect_newline, encode};

/// A parsed localisation file (`LocalisationDocument`).
pub struct LocalisationSource<'a> {
    pub file: &'a ScannedFile,
    pub text: String,
    pub encoding: Encoding,
    pub newline: &'static str,
    pub entries: Vec<reader::LocalisationEntry>,
    /// Codes of the findings that are errors or blockers.
    pub errors: Vec<String>,
}

impl<'a> LocalisationSource<'a> {
    pub fn of(file: &'a ScannedFile) -> LocalisationSource<'a> {
        let bom = file.bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let (text, _) = reader::decode(&file.bytes);
        let text = text.into_owned();
        let parsed = reader::parse_localisation_detailed(&text, file.bytes.len(), bom);
        let errors = parsed.diagnostics.retained().iter().filter(|d| d.severity == "error" || d.severity == "blocker").map(|d| d.code.to_string()).collect();
        LocalisationSource { file, newline: detect_newline(&text), encoding: detect_encoding(&file.bytes), entries: parsed.entries, errors, text }
    }

    /// `requireSafeLocalisationDocument`.
    pub fn require_safe(&self) -> Result<(), MapError> {
        if self.encoding != Encoding::Utf8Bom {
            return Err(MapError::new(
                "MAP_STATE_LOCALISATION_ENCODING_INVALID",
                "State localisation edits require an existing UTF-8 BOM source file",
                json!({ "file": self.file.relative_path, "encoding": self.encoding.name() }),
            ));
        }
        if !self.errors.is_empty() {
            return Err(MapError::new(
                "MAP_STATE_LOCALISATION_SOURCE_INVALID",
                "State localisation cannot target a malformed source file",
                json!({ "file": self.file.relative_path, "diagnostics": self.errors }),
            ));
        }
        Ok(())
    }
}

/// The active localisation files of the index, as `MapWorkspaceIndex` reads them.
pub fn localisation_files(index: &MapIndex) -> impl Iterator<Item = &ScannedFile> {
    index.active.iter().map(|&f| index.file(f)).filter(|f| {
        let value = normalized_path(&f.relative_path);
        value.ends_with(".yml") && index.roots.localisation.iter().any(|root| value == *root || value.starts_with(&format!("{root}/")))
    })
}

/// `localisationByKey.get(language:key)`: every active definition of a key.
pub fn entries_of<'a>(index: &'a MapIndex, language: &str, key: &str) -> Vec<(LocalisationSource<'a>, usize)> {
    let mut out = Vec::new();
    for file in localisation_files(index) {
        // An ASCII key appears in its file's bytes in every encoding the reader takes.
        if key.is_ascii() && !key.is_empty() && !file.bytes.windows(key.len()).any(|w| w == key.as_bytes()) {
            continue;
        }
        let source = LocalisationSource::of(file);
        let found: Vec<usize> = source.entries.iter().enumerate().filter(|(_, e)| e.language == language && e.key == key).map(|(i, _)| i).collect();
        if found.is_empty() {
            continue;
        }
        for at in found {
            out.push((LocalisationSource::of(file), at));
        }
    }
    out
}

/// `safeLocalisationRelativePath`.
pub fn safe_relative_path(index: &MapIndex, requested: &str) -> Result<String, MapError> {
    let value = requested.replace('\\', "/");
    let segments: Vec<&str> = value.split('/').collect();
    let drive = value.len() >= 2 && value.as_bytes()[0].is_ascii_alphabetic() && value.as_bytes()[1] == b':';
    let lower = value.to_lowercase();
    if value.is_empty()
        || value.contains('\0')
        || value.starts_with('/')
        || drive
        || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..")
        || !lower.ends_with(".yml")
    {
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_TARGET_INVALID",
            "State localisation target must be a safe relative .yml path",
            json!({ "file": requested }),
        ));
    }
    let normalized = normalize_relative(&value);
    if !index.roots.localisation.iter().any(|root| normalized == *root || normalized.starts_with(&format!("{root}/"))) {
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_TARGET_INVALID",
            "State localisation target must be inside a configured localisation root",
            json!({ "file": requested, "roots": index.roots.localisation }),
        ));
    }
    Ok(value)
}

/// `escapedLocalisationValue`.
pub fn escaped_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace("\r\n", "\\n").replace('\r', "\\n").replace('\n', "\\n")
}

/// `localisationEntryLine`: the entry's line with its quoted value replaced.
pub fn entry_line(source: &LocalisationSource, entry: &reader::LocalisationEntry, value: &str) -> Result<String, MapError> {
    let line = &source.text[entry.start as usize..entry.end as usize];
    let opening = line.find('"').ok_or_else(|| {
        MapError::new(
            "MAP_STATE_LOCALISATION_SOURCE_INVALID",
            "State localisation source entry has no quoted value",
            json!({ "file": source.file.display_path, "line": entry.line }),
        )
    })?;
    let mut closing = None;
    let mut escaped = false;
    for (at, c) in line[opening + 1..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            closing = Some(opening + 1 + at);
            break;
        }
    }
    let closing = closing.ok_or_else(|| {
        MapError::new(
            "MAP_STATE_LOCALISATION_SOURCE_INVALID",
            "State localisation source entry has an unclosed quoted value",
            json!({ "file": source.file.display_path, "line": entry.line }),
        )
    })?;
    Ok(format!("{}{}{}", &line[..=opening], escaped_value(value), &line[closing..]))
}

fn english_header_count(text: &str) -> usize {
    let mut count = 0;
    for line in text.split(['\n', '\r']) {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("l_english:") {
            let rest = rest.trim_start();
            if rest.is_empty() || rest.starts_with('#') {
                count += 1;
                if count >= 2 {
                    break;
                }
            }
        }
    }
    count
}

/// `appendLocalisationEntry`.
pub fn append_entry(source: &LocalisationSource, key: &str, value: &str) -> Result<Vec<u8>, MapError> {
    let headers = english_header_count(&source.text);
    if headers != 1 {
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_SOURCE_INVALID",
            "State localisation target must contain exactly one l_english declaration",
            json!({ "file": source.file.display_path, "englishHeaders": headers }),
        ));
    }
    let text = &source.text;
    let separator = if text.is_empty() || text.ends_with('\n') || text.ends_with('\r') { "" } else { source.newline };
    encode(&format!("{text}{separator}{key}: \"{}\"{}", escaped_value(value), source.newline), Encoding::Utf8Bom)
}

/// `applyEnglishLocalisationPolicy`: one English key by an `existing` or `upsert` policy.
pub fn apply_english_policy(index: &MapIndex, changes: &mut Changes, operation_id: &str, policy: Option<&Value>, key: &str) -> Result<(), MapError> {
    let Some(Value::Object(object)) = policy else {
        return Err(MapError::plain("MAP_STATE_LOCALISATION_POLICY_REQUIRED", "State creation requires an explicit existing or upsert localisation policy"));
    };
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let keys = keys.join(",");
    let method = object.get("method").and_then(Value::as_str);
    let english = object.get("language").and_then(Value::as_str) == Some("l_english");
    let existing_policy = method == Some("existing") && english && keys == "language,method";
    let value = object.get("value").and_then(Value::as_str).filter(|v| !v.is_empty());
    let file_ok = match object.get("file") {
        None => true,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => false,
    };
    let upsert_policy =
        method == Some("upsert") && english && value.is_some() && file_ok && (keys == "language,method,value" || keys == "file,language,method,value");
    if !existing_policy && !upsert_policy {
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_POLICY_REQUIRED",
            "State creation localisation policy is incomplete or unsupported",
            json!({ "requiredLanguage": "l_english", "methods": ["existing", "upsert"] }),
        ));
    }
    let entries = entries_of(index, "l_english", key);
    if entries.len() > 1 {
        let sources: Vec<Value> = entries.iter().map(|(s, at)| json!({ "file": s.file.display_path, "line": s.entries[*at].line })).collect();
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_AMBIGUOUS",
            format!("English localisation key {key} has multiple active definitions"),
            json!({ "key": key, "sources": sources }),
        ));
    }
    let current = entries.into_iter().next();
    if existing_policy {
        let Some((source, _)) = current else {
            return Err(MapError::new("MAP_STATE_LOCALISATION_MISSING", format!("English localisation key {key} does not exist"), json!({ "key": key })));
        };
        return source.require_safe();
    }
    let value = value.unwrap_or_default();
    let requested = object.get("file").and_then(Value::as_str);
    if let Some((source, at)) = current {
        source.require_safe()?;
        if let Some(requested) = requested
            && normalize_relative(&safe_relative_path(index, requested)?) != normalize_relative(&source.file.relative_path)
        {
            return Err(MapError::new(
                "MAP_STATE_LOCALISATION_TARGET_MISMATCH",
                format!("English localisation key {key} exists in a different target file"),
                json!({ "requestedFile": requested, "existingFile": source.file.relative_path }),
            ));
        }
        let entry = &source.entries[at];
        let replacement = entry_line(&source, entry, value)?;
        let text = format!("{}{}{}", &source.text[..entry.start as usize], replacement, &source.text[entry.end as usize..]);
        changes.add(&source.file.relative_path, Some(encode(&text, Encoding::Utf8Bom)?), operation_id, "text/yaml");
        return Ok(());
    }
    let Some(requested) = requested else {
        return Err(MapError::new(
            "MAP_STATE_LOCALISATION_TARGET_REQUIRED",
            "Creating an English localisation key requires an explicit target file",
            json!({ "key": key }),
        ));
    };
    let relative_path = safe_relative_path(index, requested)?;
    match index.active_file(&normalize_relative(&relative_path)).map(|f| index.file(f)) {
        None => {
            let text = format!("l_english:\n{key}: \"{}\"\n", escaped_value(value));
            changes.add(&relative_path, Some(encode(&text, Encoding::Utf8Bom)?), operation_id, "text/yaml");
        }
        Some(target) => {
            let source = LocalisationSource::of(target);
            source.require_safe()?;
            changes.add(&target.relative_path, Some(append_entry(&source, key, value)?), operation_id, "text/yaml");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_counts_headers_like_the_typescript() {
        assert_eq!(escaped_value("a\"b\\c\r\nd"), "a\\\"b\\\\c\\nd");
        assert_eq!(english_header_count("l_english:\n x:0 \"y\"\n"), 1);
        assert_eq!(english_header_count(" l_english: # c\nl_english:\n"), 2);
        assert_eq!(english_header_count("l_french:\n"), 0);
    }
}
