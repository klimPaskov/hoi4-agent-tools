//! Workspace-owned scenario suite references, read without running any case.
//!
//! Ported from `src/hoi4_agent_tools/impact/scenario-suites.ts` (`inspectImpactScenarioSuites`) and
//! the `impactScenarioSuiteReferenceSchema` of `schemas/analysis.ts`, commit `ef3d2215`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::SymbolKind;
use hoi4_engine::workspace_paths::{canonical_path, is_within};
use serde_json::{Map, Value};

use crate::wire::{Outcome, ServiceError};

const SUITE_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct SuiteMatch {
    pub suite_path: String,
    pub suite_id: String,
    pub case_id: String,
    pub via: Vec<String>,
}

#[derive(Debug, Default)]
pub struct SuiteReferences {
    pub matches: Vec<SuiteMatch>,
    pub source_hashes: BTreeMap<String, String>,
    pub unresolved: Vec<(String, String)>,
    pub scanned_suites: usize,
    pub scanned_cases: usize,
    pub omitted_matches: usize,
    pub complete: bool,
}

impl SuiteReferences {
    pub fn to_value(&self) -> Value {
        let mut value = Map::new();
        value.insert(
            "matches".into(),
            Value::Array(
                self.matches
                    .iter()
                    .map(|entry| serde_json::json!({ "suitePath": entry.suite_path, "suiteId": entry.suite_id, "caseId": entry.case_id, "via": entry.via }))
                    .collect(),
            ),
        );
        value.insert("sourceHashes".into(), serde_json::to_value(&self.source_hashes).unwrap_or(Value::Null));
        value.insert(
            "unresolved".into(),
            Value::Array(self.unresolved.iter().map(|(path, reason)| serde_json::json!({ "path": path, "reason": reason })).collect()),
        );
        value.insert("scannedSuites".into(), self.scanned_suites.into());
        value.insert("scannedCases".into(), self.scanned_cases.into());
        value.insert("omittedMatches".into(), self.omitted_matches.into());
        value.insert("complete".into(), self.complete.into());
        Value::Object(value)
    }
}

fn selector_key(kind: SymbolKind, id: &str) -> String {
    format!("{}:{id}", kind.as_str())
}

/// The shape check of `impactScenarioSuiteReferenceSchema`: the cases' ids, selectors and files.
/// A case of a suite: its id, its source selectors and its source files.
type SuiteCase = (String, Vec<(SymbolKind, String)>, Vec<String>);

fn read_suite(value: &Value) -> Result<(String, Vec<SuiteCase>), String> {
    let object = value.as_object().ok_or("Suite must be a JSON object")?;
    if object.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err("schemaVersion must be 1.0".into());
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 512)
        .ok_or("id must be a string of 1 to 512 characters")?;
    let cases = object.get("cases").and_then(Value::as_array).filter(|cases| cases.len() <= 1_000).ok_or("cases must be an array of at most 1000 cases")?;
    let mut parsed = Vec::new();
    for case in cases {
        let case = case.as_object().ok_or("A case must be an object")?;
        let case_id = case
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 512)
            .ok_or("A case id must be a string of 1 to 512 characters")?;
        let mut selectors = Vec::new();
        match case.get("sourceSelectors") {
            None => {}
            Some(Value::Array(list)) if list.len() <= 64 => {
                for entry in list {
                    let kind = entry.get("kind").and_then(Value::as_str).and_then(SymbolKind::parse).ok_or("A source selector names an unknown kind")?;
                    let id = entry
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 512)
                        .ok_or("A source selector id must be 1 to 512 characters")?;
                    selectors.push((kind, id.to_string()));
                }
            }
            Some(_) => return Err("sourceSelectors must be an array of at most 64 selectors".into()),
        }
        let mut files = Vec::new();
        match case.get("sourceFiles") {
            None => {}
            Some(Value::Array(list)) if list.len() <= 64 => {
                for entry in list {
                    let file = entry.as_str().filter(|file| source_display_path(file)).ok_or("A source file must be a scanned source display path")?;
                    files.push(file.to_string());
                }
            }
            Some(_) => return Err("sourceFiles must be an array of at most 64 paths".into()),
        }
        parsed.push((case_id.to_string(), selectors, files));
    }
    Ok((id.to_string(), parsed))
}

/// `sourceDisplayPathSchema`.
fn source_display_path(value: &str) -> bool {
    if value.is_empty() || value.encode_utf16().count() > 4096 {
        return false;
    }
    let Some(separator) = value.find(':') else { return false };
    if separator < 1 {
        return false;
    }
    let root = &value[..separator];
    let known = matches!(root, "mod" | "game" | "fixture")
        || root.strip_prefix("dependency-").is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
    if !known {
        return false;
    }
    let relative = &value[separator + 1..];
    !relative.is_empty()
        && relative.encode_utf16().count() <= 1024
        && !relative.contains('\0')
        && !relative.starts_with(['/', '\\'])
        && !(relative.len() >= 2 && relative.as_bytes()[0].is_ascii_alphabetic() && relative.as_bytes()[1] == b':')
        && !relative.replace('\\', "/").split('/').any(|part| part == "..")
}

/// `inspectImpactScenarioSuites`: `relevant_symbols` holds `kind:id` keys and `relevant_files` the
/// affected display paths.
pub fn inspect_impact_scenario_suites(
    workspace: &ToolWorkspace,
    paths: &[String],
    relevant_symbols: &HashSet<String>,
    relevant_files: &HashSet<String>,
) -> Outcome<SuiteReferences> {
    let mut result = SuiteReferences { complete: true, ..SuiteReferences::default() };
    let mut sorted: Vec<&String> = paths.iter().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    sorted.sort_by(|left, right| compare_code_units(left, right));
    let mod_root = Path::new(&workspace.mod_root);
    for relative_path in sorted {
        let joined = hoi4_engine::workspace_paths::join_relative(mod_root, relative_path);
        let candidate = canonical_path(&joined).map_err(|error| match error {
            hoi4_engine::workspace_paths::PathError::Refused(refusal) => ServiceError::new(refusal.code, refusal.message),
            hoi4_engine::workspace_paths::PathError::Io(error) => ServiceError::new("INTERNAL_ERROR", format!("Unexpected Error: {error}")),
        })?;
        if !is_within(mod_root, &candidate) {
            return Err(ServiceError::new("IMPACT_SUITE_OUTSIDE_WORKSPACE", "Scenario suite resolves outside the authorized mod root")
                .with("relativePath", relative_path.as_str()));
        }
        let outcome: Result<(), String> = (|| {
            let details = std::fs::metadata(&candidate).map_err(|error| error.to_string())?;
            if !details.is_file() || details.len() > SUITE_MAX_BYTES {
                return Err("Suite must be a JSON file no larger than 4 MiB".to_string());
            }
            let bytes = std::fs::read(&candidate).map_err(|error| error.to_string())?;
            if bytes.len() as u64 > SUITE_MAX_BYTES {
                return Err("Suite file exceeds 4 MiB".to_string());
            }
            let text = String::from_utf8_lossy(&bytes);
            let parsed: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            let (suite_id, cases) = read_suite(&parsed)?;
            result.source_hashes.insert(format!("suite:{relative_path}"), sha256_hex(&bytes));
            result.scanned_suites += 1;
            result.scanned_cases += cases.len();
            for (case_id, selectors, files) in cases {
                let mut via: Vec<String> = selectors
                    .iter()
                    .map(|(kind, id)| selector_key(*kind, id))
                    .filter(|key| relevant_symbols.contains(key))
                    .map(|key| format!("symbol:{key}"))
                    .chain(files.iter().filter(|file| relevant_files.contains(*file)).map(|file| format!("file:{file}")))
                    .collect();
                via.sort_by(|left, right| compare_code_units(left, right));
                if via.is_empty() {
                    continue;
                }
                if result.matches.len() < 10_000 {
                    result.matches.push(SuiteMatch { suite_path: relative_path.clone(), suite_id: suite_id.clone(), case_id, via });
                } else {
                    result.omitted_matches += 1;
                }
            }
            Ok(())
        })();
        if let Err(reason) = outcome {
            result.unresolved.push((relative_path.clone(), reason));
        }
    }
    result.complete = result.unresolved.is_empty() && result.omitted_matches == 0;
    Ok(result)
}

pub fn selector_key_of(kind: SymbolKind, id: &str) -> String {
    selector_key(kind, id)
}
