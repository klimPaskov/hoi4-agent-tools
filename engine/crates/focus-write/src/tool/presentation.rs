//! The titles, descriptions and icons of focuses, resolved through the shared index.
//!
//! Ported from `src/hoi4_agent_tools/focus/presentation.ts`, without decoding icon pixels
//! (`decodeIcons: false`), which is all inspect and the revision check use. The renders decode
//! icons and are not ported yet.

use std::collections::{BTreeMap, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, sort_diagnostics};
use serde_json::{Map, Value, json};

use crate::model::{ContinuousFocusPalettePlan, FocusIcon, FocusTreePlan};
use crate::tool::sources::{FocusSources, SymbolFacts};
use crate::tool::support::sorted_paths;

const LANGUAGE: &str = "l_english";

pub struct Presentation {
    /// The entries by focus id, as the evidence carries them.
    pub entries: Map<String, Value>,
    /// The focus ids whose title resolved to a source location.
    pub titled: HashSet<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub source_hashes: BTreeMap<String, String>,
    pub files_scanned: Vec<String>,
}

impl Presentation {
    /// `focusPresentationEvidence`.
    pub fn evidence(&self) -> Value {
        json!({
            "language": LANGUAGE,
            "entries": self.entries,
            "icons": {},
            "diagnostics": self.diagnostics,
            "sourceHashes": self.source_hashes,
            "filesScanned": self.files_scanned,
        })
    }
}

struct Target<'a> {
    id: &'a str,
    fallback_title: &'a str,
    title_key: &'a str,
    description_key: &'a str,
    sprite: Option<&'a str>,
    icon_location: Option<&'a SourceLocation>,
    source_location: Option<&'a SourceLocation>,
}

fn icon_of(icons: &[FocusIcon]) -> (Option<&str>, Option<&SourceLocation>) {
    match icons.first() {
        Some(FocusIcon::Static { sprite, source_location } | FocusIcon::Dynamic { sprite, source_location, .. }) => {
            (Some(sprite.as_str()), source_location.as_ref())
        }
        None => (None, None),
    }
}

fn targets<'a>(plans: &'a [FocusTreePlan], palettes: &'a [ContinuousFocusPalettePlan]) -> Vec<Target<'a>> {
    let national = plans.iter().flat_map(|plan| plan.focuses.iter()).map(|focus| {
        let (sprite, icon_location) = icon_of(&focus.icons);
        Target {
            id: &focus.id,
            fallback_title: focus.localisation.working_label.as_deref().unwrap_or(&focus.label),
            title_key: &focus.localisation.title_key,
            description_key: &focus.localisation.description_key,
            sprite,
            icon_location,
            source_location: focus.source_location.as_ref(),
        }
    });
    let continuous = palettes.iter().flat_map(|palette| palette.focuses.iter()).map(|focus| {
        let (sprite, icon_location) = icon_of(&focus.icons);
        Target {
            id: &focus.id,
            fallback_title: focus.localisation.working_label.as_deref().unwrap_or(&focus.id),
            title_key: &focus.localisation.title_key,
            description_key: &focus.localisation.description_key,
            sprite,
            icon_location,
            source_location: focus.source_location.as_ref(),
        }
    });
    let mut all: Vec<Target> = national.chain(continuous).collect();
    all.sort_by(|left, right| compare_code_units(left.id, right.id));
    all
}

/// `safeExactAssetPath`: only a path without wildcards or `..` is ever scanned for.
fn safe_exact_asset_path(value: &str) -> Option<String> {
    let forward = value.replace('\\', "/");
    let normalized = forward.strip_prefix("./").unwrap_or(&forward).trim_start_matches('/');
    let unsafe_character = normalized.contains(['*', '?', '[', ']', '{', '}', '!']);
    if normalized.is_empty() || unsafe_character || normalized.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(normalized.to_string())
}

fn title_value(symbol: Option<&SymbolFacts>) -> Option<&str> {
    symbol.and_then(|found| found.value.as_deref())
}

fn finding(code: &str, severity: Severity, message: String, location: Option<&SourceLocation>, details: Value) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Reference, message);
    diagnostic.location = location.cloned();
    diagnostic.details = details.as_object().cloned();
    diagnostic
}

pub fn resolve_focus_presentation(sources: &dyn FocusSources, plans: &[FocusTreePlan], palettes: &[ContinuousFocusPalettePlan]) -> Presentation {
    let targets = targets(plans, palettes);
    let mut entries = Map::new();
    let mut titled = HashSet::new();
    let mut diagnostics = Vec::new();
    let mut relevant: HashSet<String> = HashSet::new();
    let mut hashes: BTreeMap<String, String> = BTreeMap::new();
    // The first target of each sprite, in target order.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut icon_targets: Vec<(&str, &Target)> = Vec::new();

    for target in &targets {
        let title = sources.symbol("localisation", &format!("{LANGUAGE}:{}", target.title_key));
        let description = sources.symbol("localisation", &format!("{LANGUAGE}:{}", target.description_key));
        let mut entry = Map::new();
        entry.insert("id".into(), json!(target.id));
        entry.insert("title".into(), json!(title_value(title.as_ref()).unwrap_or(target.fallback_title)));
        if let Some(text) = title_value(description.as_ref()) {
            entry.insert("description".into(), json!(text));
        }
        entry.insert("titleKey".into(), json!(target.title_key));
        entry.insert("descriptionKey".into(), json!(target.description_key));
        titled.remove(target.id);
        if let Some(location) = title.as_ref().and_then(|found| found.location.as_ref()) {
            entry.insert("titleSourceLocation".into(), json!(location));
            titled.insert(target.id.to_string());
        }
        if let Some(location) = description.as_ref().and_then(|found| found.location.as_ref()) {
            entry.insert("descriptionSourceLocation".into(), json!(location));
        }
        if let Some(sprite) = target.sprite {
            entry.insert("iconSprite".into(), json!(sprite));
            if seen.insert(sprite) {
                icon_targets.push((sprite, target));
            }
        }
        entries.insert(target.id.to_string(), Value::Object(entry));
        for (key, symbol) in [(target.title_key, &title), (target.description_key, &description)] {
            if let Some(found) = symbol {
                relevant.insert(found.path.clone());
                continue;
            }
            let partial = sources.has_skipped_source_for_kind("localisation");
            let (code, message) = if partial {
                (
                    "FOCUS_LOCALISATION_REFERENCE_PARTIAL",
                    format!("The partial shared inventory cannot verify {LANGUAGE} localisation {key} for focus {}", target.id),
                )
            } else {
                ("FOCUS_LOCALISATION_REFERENCE_MISSING", format!("Focus {} has no {LANGUAGE} localisation for {key}", target.id))
            };
            let details = json!({ "language": LANGUAGE, "key": key, "focusId": target.id });
            diagnostics.push(finding(code, Severity::Warning, message, target.source_location, details));
        }
    }

    let declared: HashMap<&str, &str> = sources.files().into_iter().map(|file| (file.display_path.as_str(), file.sha256.as_str())).collect();
    for (sprite_name, target) in icon_targets {
        let location = target.icon_location.or(target.source_location);
        let sprite = sources.sprite(sprite_name);
        let Some(sprite) = sprite else {
            let partial = sources.has_skipped_source_for_kind("sprite");
            let (code, severity, message) = if partial {
                (
                    "FOCUS_ICON_REFERENCE_PARTIAL",
                    Severity::Warning,
                    format!("The partial shared inventory cannot verify sprite {sprite_name} for focus {}", target.id),
                )
            } else {
                ("FOCUS_ICON_REFERENCE_MISSING", Severity::Error, format!("Focus {} references missing sprite {sprite_name}", target.id))
            };
            diagnostics.push(finding(code, severity, message, location, json!({ "focusId": target.id, "sprite": sprite_name })));
            continue;
        };
        relevant.insert(sprite.source_path.clone());
        if let Some(sha256) = declared.get(sprite.source_path.as_str()) {
            hashes.insert(sprite.source_path.clone(), (*sha256).to_string());
        }
        let texture = sprite
            .texture_path
            .as_deref()
            .filter(|path| safe_exact_asset_path(path).is_some())
            .and_then(|path| sources.texture_file(path, &sprite.source_path));
        match texture {
            Some((display_path, sha256)) => {
                relevant.insert(display_path.clone());
                hashes.insert(display_path, sha256);
            }
            None => {
                let shown = sprite.texture_path.as_deref().unwrap_or("<missing>");
                diagnostics.push(finding(
                    "FOCUS_ICON_TEXTURE_MISSING",
                    Severity::Error,
                    format!("Focus {} cannot resolve sprite texture {shown}", target.id),
                    location,
                    json!({ "focusId": target.id, "sprite": sprite_name, "texturePath": sprite.texture_path }),
                ));
            }
        }
    }

    // Only sprite declarations and textures carry a hash: localisation files are read through the
    // index, not by this presentation.
    sort_diagnostics(&mut diagnostics);
    Presentation { entries, titled, diagnostics, source_hashes: hashes, files_scanned: sorted_paths(relevant) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_only_exact_asset_paths() {
        assert_eq!(safe_exact_asset_path("./gfx\\a.dds").as_deref(), Some("gfx/a.dds"));
        assert_eq!(safe_exact_asset_path("gfx/../a.dds"), None);
        assert_eq!(safe_exact_asset_path("gfx/*.dds"), None);
    }
}
