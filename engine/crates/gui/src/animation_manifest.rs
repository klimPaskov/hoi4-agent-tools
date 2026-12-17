//! The animation source manifest of a GUI sprite.
//!
//! Adapted from `src/hoi4_agent_tools/gui/animation-manifest.ts` (main b55a8aad): the safe path
//! check and the manifest schema, with the same limits. Unknown fields are refused as the strict
//! zod objects refuse them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::GuiError;

/// `isSafeAnimationSourcePath`: a workspace-relative path with forward slashes only.
pub fn is_safe_animation_source_path(value: &str) -> bool {
    if value.is_empty() || value.contains('\0') || value.contains('\\') {
        return false;
    }
    if value.starts_with('/') {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    if value.chars().any(|c| "*?[]{}()!".contains(c)) {
        return false;
    }
    !value.split('/').any(|segment| segment.is_empty() || segment == "..")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Sheet {
    pub path: String,
    pub sha256: String,
    pub frame_width: u32,
    pub frame_height: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFrame {
    pub path: String,
    pub sha256: String,
    pub anchor: Anchor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Animation {
    pub frame_count: u32,
    pub rate_fps: f64,
    pub looping: bool,
    pub play_on_show: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_on_loop: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct StaticFallback {
    pub sprite: String,
    pub path: String,
    pub sha256: String,
    pub frame_index: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GuiAnimationSourceManifestDocument {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub schema_version: u32,
    pub project_owned: bool,
    pub sprite: String,
    pub sheet: Sheet,
    pub source_frames: Vec<SourceFrame>,
    pub animation: Animation,
    pub static_fallback: StaticFallback,
}

fn invalid(message: &str) -> GuiError {
    GuiError::new("GUI_ANIMATION_SOURCE_MANIFEST_INVALID", message)
}

fn is_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check_path(path: &str) -> Result<(), GuiError> {
    if path.is_empty() || path.encode_utf16().count() > 1024 || !is_safe_animation_source_path(path) {
        return Err(invalid("Expected a safe workspace-relative path using forward slashes"));
    }
    Ok(())
}

/// Parse and validate a manifest document with the limits of the TypeScript schema.
pub fn parse_animation_manifest(value: &Value) -> Result<GuiAnimationSourceManifestDocument, GuiError> {
    let document: GuiAnimationSourceManifestDocument =
        serde_json::from_value(value.clone()).map_err(|error| invalid(&error.to_string()))?;
    let name_ok = |text: &str| !text.is_empty() && text.encode_utf16().count() <= 256;
    if document.schema_version != 1 || !document.project_owned {
        return Err(invalid("schemaVersion must be 1 and projectOwned must be true"));
    }
    if !name_ok(&document.sprite) || !name_ok(&document.static_fallback.sprite) {
        return Err(invalid("sprite names must be 1 to 256 characters"));
    }
    check_path(&document.sheet.path)?;
    check_path(&document.static_fallback.path)?;
    let frame_size_ok = |size: u32| (1..=16_384).contains(&size);
    if !is_hash(&document.sheet.sha256)
        || !is_hash(&document.static_fallback.sha256)
        || !frame_size_ok(document.sheet.frame_width)
        || !frame_size_ok(document.sheet.frame_height)
    {
        return Err(invalid("the sheet needs a SHA-256 and a frame size of 1 to 16384"));
    }
    if !(2..=1024).contains(&document.source_frames.len()) {
        return Err(invalid("sourceFrames must hold 2 to 1024 frames"));
    }
    for frame in &document.source_frames {
        check_path(&frame.path)?;
        if !is_hash(&frame.sha256) || frame.anchor.x < 0.0 || frame.anchor.y < 0.0 {
            return Err(invalid("a source frame needs a SHA-256 and a non-negative anchor"));
        }
    }
    let animation = &document.animation;
    if !(2..=1024).contains(&animation.frame_count)
        || !(animation.rate_fps > 0.0 && animation.rate_fps <= 10_000.0)
        || animation.pause_on_loop.is_some_and(|pause| !(0.0..=86_400.0).contains(&pause))
    {
        return Err(invalid("the animation frame count, rate or pause is out of range"));
    }
    if document.static_fallback.frame_index > 1023 {
        return Err(invalid("staticFallback.frameIndex must be 0 to 1023"));
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest() -> Value {
        let hash = "a".repeat(64);
        json!({
            "schemaVersion": 1,
            "projectOwned": true,
            "sprite": "GFX_x",
            "sheet": { "path": "gfx/x.png", "sha256": hash, "frameWidth": 8, "frameHeight": 8 },
            "sourceFrames": [
                { "path": "a/1.png", "sha256": hash, "anchor": { "x": 0, "y": 0 } },
                { "path": "a/2.png", "sha256": hash, "anchor": { "x": 1, "y": 2 } }
            ],
            "animation": { "frameCount": 2, "rateFps": 12, "looping": true, "playOnShow": false },
            "staticFallback": { "sprite": "GFX_x_still", "path": "gfx/still.png", "sha256": hash, "frameIndex": 0 }
        })
    }

    #[test]
    fn accepts_a_valid_manifest() {
        assert!(parse_animation_manifest(&manifest()).is_ok());
    }

    #[test]
    fn refuses_unsafe_paths_unknown_fields_and_short_animations() {
        for path in ["", "/abs", "C:/x", "a\\b", "a/../b", "a//b", "a/*.png", "a/(b)"] {
            assert!(!is_safe_animation_source_path(path), "{path}");
        }
        assert!(is_safe_animation_source_path("gfx/x.png"));
        let mut unsafe_sheet = manifest();
        unsafe_sheet["sheet"]["path"] = json!("../x.png");
        assert!(parse_animation_manifest(&unsafe_sheet).is_err());
        let mut extra = manifest();
        extra["surprise"] = json!(1);
        assert!(parse_animation_manifest(&extra).is_err());
        let mut short = manifest();
        short["animation"]["frameCount"] = json!(1);
        assert!(parse_animation_manifest(&short).is_err());
    }
}
