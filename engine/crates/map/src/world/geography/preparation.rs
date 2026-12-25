//! Ported from `src/hoi4_agent_tools/map/geography/preparation.ts`: load (inline or from the bytes
//! of a workspace file), resolve and validate the geography of one `create_world` operation.
//!
//! The workspace guard of `readGeographyModelSource` (canonical path inside the mod root, one
//! open, identity check) stays with the caller, which hands the bytes it read to `read_file`.

use hoi4_core::canonical::{canonical_json, sha256_hex};
use hoi4_core::files::RootKind;
use serde::Serialize;
use serde_json::{Value, json};

use super::GeographyFrame;
use super::resolve::{GeographyEdgePolicy, GeographyResolution, GeographyResolveOptions, resolve_geography};
use super::schema::{
    GEOGRAPHY_SOURCE_MAX_BYTES, GeographyModelInput, GeographyReadError, GeographySchemaError, geography_model_from_text, geography_model_from_value,
};
use crate::model::MapError;

/// Default world size, mirroring `create_world` for worlds without a reference image.
pub const GEOGRAPHY_DEFAULT_FRAME: GeographyFrame = GeographyFrame { width: 1_024, height: 512 };
/// Default size of a world built from a reference image.
pub const GEOGRAPHY_REFERENCE_FRAME: GeographyFrame = GeographyFrame { width: 5_632, height: 2_048 };

/// The part of a `create_world` operation geography preparation reads.
#[derive(Clone, Copy, Debug)]
pub struct GeographyOperationInput<'a> {
    pub id: &'a str,
    pub width: Option<usize>,
    pub height: Option<usize>,
    pub geography: Option<&'a Value>,
    pub geography_path: Option<&'a str>,
    pub has_reference: bool,
    pub edge: Option<&'a GeographyEdgePolicy>,
}

/// The evidence of a geography file, recorded as a read dependency of the write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeographyFileEvidence {
    pub absolute_path: String,
    pub display_path: String,
    pub relative_path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    pub size: u64,
    pub modified_ms: u64,
    pub sha256: String,
}

/// What the caller read for `geographyPath`.
#[derive(Clone, Debug)]
pub struct GeographyFile {
    pub absolute_path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    pub modified_ms: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum GeographySource {
    Inline { bytes: usize, sha256: String },
    File { bytes: usize, sha256: String, evidence: GeographyFileEvidence },
}

/// `PreparedGeography`: the resolution with its source and frame.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedGeography {
    #[serde(flatten)]
    pub resolution: GeographyResolution,
    pub operation_id: String,
    pub source: GeographySource,
    pub frame: GeographyFrame,
    /// True when a reference image also supplies the coast.
    pub has_reference: bool,
}

fn schema_failure(error: &GeographySchemaError) -> MapError {
    let shown: Vec<String> = error
        .issues
        .iter()
        .take(3)
        .map(|issue| {
            let path = issue.path_text();
            format!("{}: {}", if path.is_empty() { "(root)" } else { path.as_str() }, issue.message)
        })
        .collect();
    let more = if error.issues.len() > 3 { format!(" (and {} more)", error.issues.len() - 3) } else { String::new() };
    let issues: Vec<Value> = error.issues.iter().take(20).map(|issue| json!({ "path": issue.path_text(), "message": issue.message })).collect();
    MapError::new(
        "MAP_GEOGRAPHY_SCHEMA_INVALID",
        format!("The geography model does not match schema version 1: {}{more}", shown.join("; ")),
        json!({ "issueCount": error.issues.len(), "issues": issues }),
    )
}

/// The workspace-relative form of `geographyPath`, refused unless it names a `.json` file.
pub fn geography_relative_path(requested: &str) -> Result<String, MapError> {
    let relative = requested.replace('\\', "/");
    if !relative.to_ascii_lowercase().ends_with(".json") || relative.contains(':') {
        return Err(MapError::plain("MAP_GEOGRAPHY_PATH_INVALID", "Geography must name a workspace-relative .json file"));
    }
    Ok(relative)
}

/// The model and source evidence of a geography file.
fn read_file(relative_path: String, file: GeographyFile) -> Result<(GeographyModelInput, GeographySource), MapError> {
    let size = file.bytes.len();
    if !(1..=GEOGRAPHY_SOURCE_MAX_BYTES).contains(&size) {
        return Err(MapError::new(
            "MAP_GEOGRAPHY_SOURCE_TOO_LARGE",
            format!("Geography source must hold between 1 byte and {GEOGRAPHY_SOURCE_MAX_BYTES} bytes"),
            json!({ "limit": GEOGRAPHY_SOURCE_MAX_BYTES }),
        ));
    }
    let sha256 = sha256_hex(&file.bytes);
    let decoded = String::from_utf8_lossy(&file.bytes);
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    let model = geography_model_from_text(text).map_err(|error| match error {
        GeographyReadError::Json(_) => MapError::plain("MAP_GEOGRAPHY_JSON_INVALID", "Geography source is not valid JSON"),
        GeographyReadError::Schema(error) => schema_failure(&error),
    })?;
    let evidence = GeographyFileEvidence {
        absolute_path: file.absolute_path,
        display_path: format!("mod:{relative_path}"),
        relative_path,
        root_kind: file.root_kind,
        load_order: file.load_order,
        size: size as u64,
        modified_ms: file.modified_ms,
        sha256: sha256.clone(),
    };
    Ok((model, GeographySource::File { bytes: size, sha256, evidence }))
}

/// `prepareGeography`. Model defects are diagnostics of the answer; only unusable input (bad path,
/// bad JSON, schema mismatch, oversize, both sources given) is an error. `load` reads the file of
/// a `geographyPath` behind the caller's workspace guard.
pub fn prepare_geography(
    operation: GeographyOperationInput<'_>,
    load: impl FnOnce(&str) -> Result<GeographyFile, MapError>,
) -> Result<PreparedGeography, MapError> {
    if operation.geography.is_some() && operation.geography_path.is_some() {
        return Err(MapError::plain("MAP_GEOGRAPHY_SOURCE_AMBIGUOUS", "Give the geography inline (geography) or by file (geographyPath), not both"));
    }
    let fallback = if operation.has_reference { GEOGRAPHY_REFERENCE_FRAME } else { GEOGRAPHY_DEFAULT_FRAME };
    let frame = GeographyFrame { width: operation.width.unwrap_or(fallback.width), height: operation.height.unwrap_or(fallback.height) };
    let (model, source) = if let Some(path) = operation.geography_path {
        let relative = geography_relative_path(path)?;
        let file = load(&relative)?;
        read_file(relative, file)?
    } else {
        let inline = operation.geography.unwrap_or(&Value::Null);
        let text = canonical_json(inline);
        if text.len() > GEOGRAPHY_SOURCE_MAX_BYTES {
            return Err(MapError::new(
                "MAP_GEOGRAPHY_SOURCE_TOO_LARGE",
                format!("The inline geography exceeds {GEOGRAPHY_SOURCE_MAX_BYTES} bytes; write it to a workspace file and pass geographyPath"),
                json!({ "limit": GEOGRAPHY_SOURCE_MAX_BYTES }),
            ));
        }
        let model = geography_model_from_value(inline).map_err(|error| schema_failure(&error))?;
        (model, GeographySource::Inline { bytes: text.len(), sha256: sha256_hex(text.as_bytes()) })
    };
    let mut options = GeographyResolveOptions::new(frame);
    options.has_reference = operation.has_reference;
    options.edge = operation.edge.copied();
    options.operation_id = Some(operation.id.to_string());
    let resolution = resolve_geography(&model, &options);
    Ok(PreparedGeography { resolution, operation_id: operation.id.to_string(), source, frame, has_reference: operation.has_reference })
}
