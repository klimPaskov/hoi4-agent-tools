//! Font definitions as one language sees them.
//!
//! Adapted from `src/hoi4_agent_tools/gui/font-catalog.ts` (main 2be6b32). Game 1.20.3 defines
//! interface fonts as `truetypefont` entries with `language_override` blocks and a `fontfiles` set
//! whose groups list font files per language. Older games use `bitmapfont` entries with `.fnt`
//! files. `normalizedFont` of the TypeScript file only serves a test shared with the Rust preview
//! and is not ported.

use crate::types::{GuiFontDefinition, GuiFontFileGroup};

fn has_language(languages: &[String], language: &str) -> bool {
    let wanted = language.to_lowercase();
    languages.iter().any(|candidate| candidate.to_lowercase() == wanted)
}

/// The files of the first group that names the language, else of the `l_english` group, else of
/// the first group.
pub fn font_files_for_language(groups: &[GuiFontFileGroup], language: &str) -> Vec<String> {
    groups
        .iter()
        .find(|group| has_language(&group.languages, language))
        .or_else(|| groups.iter().find(|group| has_language(&group.languages, "l_english")))
        .or_else(|| groups.first())
        .map_or_else(Vec::new, |group| group.files.clone())
}

/// A `truetypefont` definition for one language: the files of its set's group for that language
/// and every `language_override` that names the language applied in order. Other definitions are
/// returned unchanged.
pub fn true_type_for_language(definition: &GuiFontDefinition, language: &str) -> GuiFontDefinition {
    let mut resolved = definition.clone();
    if definition.kind != "truetypefont" {
        return resolved;
    }
    resolved.asset_paths = font_files_for_language(definition.font_file_groups.as_deref().unwrap_or(&[]), language);
    for change in definition.language_overrides.as_deref().unwrap_or(&[]) {
        if !has_language(&change.languages, language) {
            continue;
        }
        resolved.size = change.size.or(resolved.size);
        resolved.line_height = change.line_height.or(resolved.line_height);
        resolved.baseline = change.baseline.or(resolved.baseline);
        resolved.antialias = change.antialias.or(resolved.antialias);
        resolved.colour = change.colour.clone().or(resolved.colour);
        resolved.border_colour = change.border_colour.clone().or(resolved.border_colour);
    }
    resolved
}
