//! The GUI source graph: GUI, GFX, scripted GUI, scripted localisation, localisation and asset
//! files, what they define and how the definitions link.
//!
//! Adapted from `src/hoi4_agent_tools/gui/source-graph.ts` (main 2be6b32). The Clausewitz and
//! localisation readers are the TypeScript-equivalent ones of `hoi4_engine::symbol_index`. Every
//! file is read once per build, in parallel; the walk over the results is in the TypeScript order,
//! because diagnostics, budgets and first-definition-wins rules depend on it.
//!
//! Differences that cannot be avoided: the two messages of
//! `GUI_ANIMATION_SOURCE_MANIFEST_INVALID` carry the wording of V8's `JSON.parse` and of zod in
//! TypeScript and of `serde_json` here. The `providedIndex` argument of `buildGuiSourceGraph`
//! (rewrite previews) is not ported.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use hoi4_core::canonical::{canonical_json, compare_code_units, hash_canonical};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, SourcePosition, sort_diagnostics};
use hoi4_engine::symbol_index::reader::{
    Assignment, Block, Document, Entry, Localisation, LocalisationEntry, SourceDiagnostic, Value as Node, decode, is_js_space, parse_clausewitz_detailed,
    parse_localisation_detailed, windows_1252_loss,
};
use hoi4_engine::symbol_index::records::Positions;
use hoi4_engine::symbol_index::{RootKind, SymbolKind, possible_symbol_kinds_of};
use rayon::prelude::*;
use regex::Regex;
use serde_json::{Map, Number, Value, json};

use crate::animation_manifest::parse_animation_manifest;
use crate::error::GuiError;
use crate::font_catalog::font_files_for_language;
use crate::jsfmt::js_round;
use crate::limits::{GUI_GRAPH_MAX_EDGES, GUI_GRAPH_MAX_ELEMENTS, GUI_GRAPH_MAX_NODES};
use crate::types::*;

/// One scanned file the graph is built from (`ScannedFile`).
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub display_path: String,
    pub relative_path: String,
    pub root_kind: RootKind,
    pub load_order: i64,
    pub sha256: String,
    pub bytes: Arc<Vec<u8>>,
    /// A higher layer replaces the file (`shadowedBy`).
    pub shadowed: bool,
}

const EXPLICIT_ELEMENT_TYPES: [&str; 22] = [
    "containerwindowtype",
    "windowtype",
    "eu3dialogtype",
    "icontype",
    "buttontype",
    "guibuttontype",
    "instanttextboxtype",
    "textboxtype",
    "gridboxtype",
    "dynamicgridboxtype",
    "listboxtype",
    "smoothlistboxtype",
    "scrollbartype",
    "extendedscrollbartype",
    "checkboxtype",
    "editboxtype",
    "overlappingelementsboxtype",
    "shieldtype",
    "progressbartype",
    "scrollabletextboxtype",
    "browsertype",
    "mapicontype",
];

const SPRITE_TYPES: [&str; 6] = ["spritetype", "textspritetype", "frameanimatedspritetype", "corneredtilespritetype", "progressbartype", "maskedshieldtype"];

const MODELLED_ATTRIBUTES: [&str; 41] = [
    "name",
    "position",
    "size",
    "orientation",
    "origo",
    "scale",
    "clipping",
    "background",
    "spriteType",
    "quadTextureSprite",
    "frame",
    "text",
    "font",
    "fontSize",
    "text_color_code",
    "maxWidth",
    "maxHeight",
    "fixedsize",
    "multiline",
    "format",
    "buttonText",
    "buttonFont",
    "alwaystransparent",
    "allwaystransparent",
    "clickThrough",
    "spacing",
    "slotsize",
    "max_slots_horizontal",
    "max_slots_vertical",
    "priority",
    "minValue",
    "maxValue",
    "startValue",
    "centerposition",
    "vertical_alignment",
    "hide",
    "hidden",
    "visible",
    "show",
    "enabled",
    "context_aware_text",
];

const IGNORED_ATTRIBUTES: [&str; 32] = [
    "margin",
    "pdx_tooltip",
    "pdx_tooltip_delayed",
    "hint_tag",
    "horizontal",
    "verticalScrollbar",
    "horizontalScrollbar",
    "scrollbartype",
    "scrollbarType",
    "drag_scroll",
    "autohide_scrollbars",
    "scroll_wheel_factor",
    "smooth_scrolling",
    "borderSize",
    "stepSize",
    "fullScreen",
    "moveable",
    "show_position",
    "hide_position",
    "show_animation_type",
    "hide_animation_type",
    "animation_type",
    "animation_time",
    "fade_time",
    "fade_type",
    "show_sound",
    "hide_sound",
    "clicksound",
    "oversound",
    "shortcut",
    "web_link",
    "cost",
];

/// How the renderer treats one attribute of an element (`GuiElementAttributeFidelity`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeFidelity {
    Modelled,
    Ignored,
    Unsupported,
    Structural,
}

/// `guiElementAttributeFidelity`.
pub fn gui_element_attribute_fidelity(key: &str, element_type: Option<&str>) -> AttributeFidelity {
    let element_type = element_type.unwrap_or("").to_lowercase();
    let is = |names: &[&str]| names.iter().any(|name| name.eq_ignore_ascii_case(key));
    if element_type == "extendedscrollbartype" && is(&["horizontal", "slider", "track", "decreaseButton", "increaseButton"]) {
        return AttributeFidelity::Modelled;
    }
    if matches!(element_type.as_str(), "containerwindowtype" | "windowtype" | "expandedwindow")
        && is(&["verticalScrollbar", "horizontalScrollbar", "autohide_scrollbars", "margin"])
    {
        return AttributeFidelity::Structural;
    }
    if element_type == "scrollbartype" && is(&["horizontal", "slider", "track", "leftbutton", "rightbutton", "borderSize"]) {
        return AttributeFidelity::Modelled;
    }
    if is(&MODELLED_ATTRIBUTES) {
        return AttributeFidelity::Modelled;
    }
    if is(&IGNORED_ATTRIBUTES) {
        return AttributeFidelity::Ignored;
    }
    if ends_with_type(key) {
        return AttributeFidelity::Structural;
    }
    AttributeFidelity::Unsupported
}

fn ends_with_type(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b"type")
}

/// `deterministicId`.
pub fn deterministic_id(prefix: &str, value: &Value) -> String {
    format!("{prefix}_{}", &hash_canonical(value)[..24])
}

/// `normalizeAssetPath`.
pub fn normalize_asset_path(value: &str) -> String {
    let forward = value.replace('\\', "/");
    let trimmed = if forward.starts_with('/') { forward.trim_start_matches('/') } else { forward.strip_prefix("./").unwrap_or(&forward) };
    let mut out = String::with_capacity(trimmed.len());
    for character in trimmed.chars() {
        if character == '/' && out.ends_with('/') {
            continue;
        }
        out.push(character);
    }
    out.to_lowercase()
}

/// `path.posix.basename`.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// `path.posix.extname`, with the dot.
fn extension(path: &str) -> &str {
    let name = basename(path);
    match name.rfind('.') {
        Some(at) if at > 0 && name != ".." => &name[at..],
        _ => "",
    }
}

fn texture_node_for<'a>(texture_nodes: &'a HashMap<String, String>, texture_path: &str) -> Option<&'a String> {
    const RASTER: [&str; 4] = [".png", ".bmp", ".tga", ".dds"];
    let normalized = normalize_asset_path(texture_path);
    let found = texture_nodes.get(&normalized);
    let own = extension(&normalized);
    if found.is_some() || !RASTER.contains(&own) {
        return found;
    }
    let stem = &normalized[..normalized.len() - own.len()];
    RASTER.iter().filter(|candidate| **candidate != own).find_map(|candidate| texture_nodes.get(&format!("{stem}{candidate}")))
}

/// `/^-?(?:\d+\.?\d*|\.\d+)$/`.
fn is_plain_number(value: &str) -> bool {
    let rest = value.strip_prefix('-').unwrap_or(value);
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    match rest.split_once('.') {
        None => !rest.is_empty() && digits(rest),
        Some((whole, fraction)) => digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty()),
    }
}

/// `Number(value)` of a JavaScript string; `NaN` when it is not a number.
pub fn js_parse_number(value: &str) -> f64 {
    let text = value.trim_matches(is_js_space);
    if text.is_empty() {
        return 0.0;
    }
    for (prefixes, radix) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(digits) = prefixes.iter().find_map(|prefix| text.strip_prefix(prefix)) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |number| number as f64);
        }
    }
    match text {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn number_value(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

type Constants = HashMap<String, String>;

fn scalar_value(value: &str, constants: &Constants) -> Value {
    let expanded = constants.get(value).map_or(value, String::as_str);
    if is_plain_number(expanded) {
        return number_value(expanded.parse().unwrap_or(0.0));
    }
    match expanded {
        "yes" => Value::Bool(true),
        "no" => Value::Bool(false),
        _ => Value::String(expanded.to_string()),
    }
}

fn node_value(value: &Node<'_>, constants: &Constants) -> Value {
    match value {
        Node::Scalar(scalar) => scalar_value(&scalar.value, constants),
        Node::Block(block) => block_value(block, constants),
    }
}

/// `sourceValueToProperty` of a block.
fn block_value(block: &Block<'_>, constants: &Constants) -> Value {
    let mut result = Map::new();
    let mut unnamed = Vec::new();
    for entry in &block.entries {
        match entry {
            Entry::Scalar(scalar) => unnamed.push(scalar_value(&scalar.value, constants)),
            Entry::Block(nested) => unnamed.push(block_value(nested, constants)),
            Entry::Assignment(assignment) => {
                let next = node_value(&assignment.value, constants);
                match result.get_mut(assignment.key.value.as_ref()) {
                    None => {
                        result.insert(assignment.key.value.to_string(), next);
                    }
                    Some(Value::Array(previous)) => previous.push(next),
                    Some(previous) => {
                        let first = previous.take();
                        *previous = Value::Array(vec![first, next]);
                    }
                }
            }
        }
    }
    if !unnamed.is_empty() {
        result.insert("$values".into(), Value::Array(unnamed));
    }
    Value::Object(result)
}

fn attributes_of(value: Value) -> BTreeMap<String, Value> {
    match value {
        Value::Object(members) => members.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}

fn constants_for(root: &Block<'_>) -> Constants {
    root.assignments()
        .filter(|assignment| assignment.key.value.starts_with('@'))
        .filter_map(|assignment| match &assignment.value {
            Node::Scalar(scalar) => Some((assignment.key.value.to_string(), scalar.value.to_string())),
            Node::Block(_) => None,
        })
        .collect()
}

fn as_block<'b, 'a>(value: &'b Node<'a>) -> Option<&'b Block<'a>> {
    match value {
        Node::Block(block) => Some(block),
        Node::Scalar(_) => None,
    }
}

fn first_scalar_ci<'b>(block: &'b Block<'_>, keys: &[&str]) -> Option<&'b str> {
    block.assignments().find_map(|assignment| match &assignment.value {
        Node::Scalar(scalar) if keys.iter().any(|key| key.eq_ignore_ascii_case(&assignment.key.value)) => Some(scalar.value.as_ref()),
        _ => None,
    })
}

fn owned_scalar_ci(block: &Block<'_>, keys: &[&str]) -> Option<String> {
    first_scalar_ci(block, keys).map(str::to_string)
}

fn number_scalar(block: &Block<'_>, keys: &[&str]) -> Option<f64> {
    first_scalar_ci(block, keys).filter(|value| is_plain_number(value)).and_then(|value| value.parse().ok())
}

fn bool_scalar(block: &Block<'_>, keys: &[&str]) -> Option<bool> {
    match first_scalar_ci(block, keys) {
        Some("yes") => Some(true),
        Some("no") => Some(false),
        _ => None,
    }
}

fn scalar_list(block: &Block<'_>) -> impl Iterator<Item = String> + '_ {
    block.scalars().map(|scalar| scalar.value.to_string())
}

fn child_scalar_lists(block: &Block<'_>, key: &str) -> Vec<String> {
    block.child_blocks(key).flat_map(scalar_list).collect()
}

fn colour_channels(block: &Block<'_>) -> Option<String> {
    let channels: Vec<f64> = block.scalars().map(|scalar| js_parse_number(&scalar.value)).collect();
    if channels.len() < 3 || channels.iter().take(4).any(|channel| !channel.is_finite()) {
        return None;
    }
    let normalized = channels.iter().take(4).all(|channel| (0.0..=1.0).contains(channel));
    let factor = if normalized { 255.0 } else { 1.0 };
    let mut bytes: Vec<u8> = channels.iter().take(4).map(|channel| js_round(channel * factor).clamp(0.0, 255.0) as u8).collect();
    bytes.resize(4, 255);
    Some(format!("#{:02x}{:02x}{:02x}{:02x}", bytes[0], bytes[1], bytes[2], bytes[3]))
}

fn paradox_colour(value: &str) -> Option<String> {
    let trimmed = value.trim_matches(is_js_space);
    let digits = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match digits.len() {
        6 => Some(format!("#{}ff", digits.to_ascii_lowercase())),
        8 => Some(format!("#{}{}", &digits[2..], &digits[..2]).to_ascii_lowercase()),
        _ => None,
    }
}

fn colour_from(block: &Block<'_>, keys: &[&str]) -> Option<String> {
    let assignment = block.assignments().find(|assignment| keys.iter().any(|key| key.eq_ignore_ascii_case(&assignment.key.value)))?;
    match &assignment.value {
        Node::Scalar(scalar) => paradox_colour(&scalar.value),
        Node::Block(channels) => colour_channels(channels),
    }
}

fn text_colours_from(block: &Block<'_>) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    let Some(colours) = block.child_blocks("textcolors").next() else { return result };
    for assignment in colours.assignments() {
        if let Some(mut colour) = as_block(&assignment.value).and_then(colour_channels) {
            colour.truncate(7);
            result.insert(assignment.key.value.to_string(), colour);
        }
    }
    result
}

fn size_of(block: &Block<'_>) -> Option<GuiSize> {
    Some(GuiSize { width: number_scalar(block, &["width", "x"])?, height: number_scalar(block, &["height", "y"])? })
}

fn size_from(block: &Block<'_>) -> Option<GuiSize> {
    block.child_blocks("size").next().and_then(size_of)
}

fn nested_size_from(block: &Block<'_>, key: &str) -> Option<GuiSize> {
    block.assignments().find_map(|assignment| if assignment.key.value.eq_ignore_ascii_case(key) { as_block(&assignment.value) } else { None }).and_then(size_of)
}

/// One decoded file with the positions its locations are computed from.
struct Text<'t> {
    display: &'t str,
    text: &'t str,
    positions: Positions<'t>,
}

impl<'t> Text<'t> {
    fn new(display: &'t str, text: &'t str) -> Self {
        Text { display, text, positions: Positions::new(text) }
    }

    fn position(&self, byte: u32) -> SourcePosition {
        let [line, column, offset] = self.positions.position(byte);
        SourcePosition { line, column, offset }
    }

    fn location(&self, start: u32, end: u32, symbol: Option<&str>) -> SourceLocation {
        SourceLocation { path: self.display.to_string(), start: self.position(start), end: self.position(end), symbol: symbol.map(str::to_string) }
    }

    fn assignment_location(&self, assignment: &Assignment<'_>, symbol: &str) -> SourceLocation {
        self.location(assignment.key.start, value_end(&assignment.value), Some(symbol))
    }

    fn slice(&self, start: u32, end: u32) -> String {
        self.text.get(start as usize..end as usize).unwrap_or_default().to_string()
    }

    fn raw_assignment(&self, assignment: &Assignment<'_>) -> String {
        self.slice(assignment.key.start, value_end(&assignment.value))
    }

    fn raw_block(&self, block: &Block<'_>) -> String {
        self.slice(block.start, block.end)
    }

    fn raw_value(&self, value: &Node<'_>) -> String {
        match value {
            Node::Scalar(scalar) => self.slice(scalar.start, scalar.end),
            Node::Block(block) => self.raw_block(block),
        }
    }

    fn diagnostic(&self, diagnostic: &SourceDiagnostic) -> Option<Diagnostic> {
        serde_json::from_value(self.positions.diagnostic(self.display, diagnostic)).ok()
    }
}

fn value_end(value: &Node<'_>) -> u32 {
    match value {
        Node::Scalar(scalar) => scalar.end,
        Node::Block(block) => block.end,
    }
}

fn is_gui_element(assignment: &Assignment<'_>, parent_type: Option<&str>) -> bool {
    let Some(block) = as_block(&assignment.value) else { return false };
    let key = assignment.key.value.to_lowercase();
    if parent_type.is_some_and(|parent| parent.eq_ignore_ascii_case("dropdownboxtype")) && (key == "expandedwindow" || key == "expandbutton") {
        return true;
    }
    EXPLICIT_ELEMENT_TYPES.contains(&key.as_str()) || (ends_with_type(&key) && block.first_scalar("name").is_some())
}

/// `/(?:^|\s)<word>\s*=/` over the file's text.
fn assigns_word(text: &str, word: &str) -> bool {
    text.match_indices(word)
        .any(|(at, found)| text[..at].chars().next_back().is_none_or(is_js_space) && text[at + found.len()..].trim_start_matches(is_js_space).starts_with('='))
}

fn file_kind(file: &SourceFile) -> Option<&'static str> {
    let lower = file.relative_path.to_lowercase();
    if lower.starts_with("hoi4_agent/animation_sources/") && lower.ends_with(".json") {
        return Some("animation_source_manifest");
    }
    if lower.ends_with(".gui") {
        return Some("gui_file");
    }
    if lower.ends_with(".gfx") {
        return Some("gfx_file");
    }
    if lower.ends_with(".txt") && (lower.contains("common/scripted_guis/") || lower.contains("common/focus_inlay_windows/")) {
        return Some("scripted_gui_file");
    }
    if lower.contains("common/scripted_localisation/") && lower.ends_with(".txt") {
        return Some("scripted_localisation_file");
    }
    if lower.ends_with(".txt") {
        let source = String::from_utf8_lossy(&file.bytes);
        if assigns_word(&source, "scripted_gui") {
            return Some("scripted_gui_file");
        }
        if assigns_word(&source, "defined_text") {
            return Some("scripted_localisation_file");
        }
    }
    lower.ends_with(".yml").then_some("localisation_file")
}

fn budget(code: &str, message: &str, entries: Vec<(&str, Value)>) -> GuiError {
    GuiError::with_details(code, message, entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

fn add_domain_entry<T>(entries: &mut Vec<T>, entry: T, domain: &str, maximum: usize) -> Result<(), GuiError> {
    if entries.len() >= maximum {
        return Err(budget(
            "GUI_GRAPH_DOMAIN_BUDGET_BLOCKED",
            &format!("GUI source graph exceeds the fixed {domain} ceiling during construction"),
            vec![("domain", json!(domain)), ("entries", json!(entries.len() + 1)), ("maximumEntries", json!(maximum))],
        ));
    }
    entries.push(entry);
    Ok(())
}

fn metadata<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

/// Adds the entry when the value is present, as a spread of an optional field does.
fn put<T: serde::Serialize>(map: &mut BTreeMap<String, Value>, key: &str, value: Option<&T>) {
    if let Some(value) = value.and_then(|value| serde_json::to_value(value).ok()) {
        map.insert(key.to_string(), value);
    }
}

#[derive(Default)]
struct Graph {
    nodes: Vec<GuiSourceNode>,
    node_ids: HashSet<String>,
    edges: Vec<GuiSourceEdge>,
}

impl Graph {
    fn node(
        &mut self,
        id: String,
        kind: &str,
        name: &str,
        path: &str,
        location: Option<SourceLocation>,
        metadata: BTreeMap<String, Value>,
    ) -> Result<(), GuiError> {
        if self.nodes.len() >= GUI_GRAPH_MAX_NODES {
            return Err(budget(
                "GUI_GRAPH_NODE_BUDGET_BLOCKED",
                "GUI source graph exceeds the fixed node ceiling during construction",
                vec![("nodes", json!(self.nodes.len() + 1)), ("maximumNodes", json!(GUI_GRAPH_MAX_NODES))],
            ));
        }
        self.node_ids.insert(id.clone());
        self.nodes.push(GuiSourceNode { id, kind: kind.to_string(), name: name.to_string(), path: path.to_string(), location, metadata });
        Ok(())
    }

    fn edge(
        &mut self,
        kind: &str,
        from: &str,
        to: &str,
        resolved: bool,
        metadata: BTreeMap<String, Value>,
        location: Option<&SourceLocation>,
    ) -> Result<(), GuiError> {
        if self.edges.len() >= GUI_GRAPH_MAX_EDGES {
            return Err(budget(
                "GUI_GRAPH_EDGE_BUDGET_BLOCKED",
                "GUI source graph exceeds the fixed edge ceiling during construction",
                vec![("edges", json!(self.edges.len() + 1)), ("maximumEdges", json!(GUI_GRAPH_MAX_EDGES))],
            ));
        }
        let id = deterministic_id("gui_edge", &json!({ "kind": kind, "from": from, "to": to, "metadata": metadata }));
        self.edges.push(GuiSourceEdge {
            id,
            kind: kind.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            resolved,
            partial_inventory: None,
            location: location.cloned(),
            metadata,
        });
        Ok(())
    }

    fn contains(&mut self, from: &str, to: &str, location: Option<&SourceLocation>) -> Result<(), GuiError> {
        self.edge("contains", from, to, true, BTreeMap::new(), location)
    }
}

/// The part of the shared `SymbolIndex` the GUI graph uses: which sources were too large to read
/// and the parser diagnostics of the workspace's own files.
struct Coverage {
    complete: bool,
    skipped_count: u64,
    skipped_sources: Vec<Value>,
    skipped_kinds: Vec<SymbolKind>,
    skipped_paths: HashSet<String>,
    diagnostics: Vec<Diagnostic>,
    truncated: bool,
}

const INDEX_DIAGNOSTIC_LIMIT: usize = 10_000;
const INDEX_SKIPPED_SOURCE_SAMPLE_LIMIT: usize = 100;

impl Coverage {
    fn new() -> Self {
        Coverage {
            complete: true,
            skipped_count: 0,
            skipped_sources: Vec::new(),
            skipped_kinds: Vec::new(),
            skipped_paths: HashSet::new(),
            diagnostics: Vec::new(),
            truncated: false,
        }
    }

    fn add(&mut self, diagnostic: Diagnostic) {
        if self.truncated {
            return;
        }
        if self.diagnostics.len() < INDEX_DIAGNOSTIC_LIMIT {
            self.diagnostics.push(diagnostic);
            return;
        }
        let mut marker = Diagnostic::new(
            "INDEX_DIAGNOSTICS_TRUNCATED",
            Severity::Blocker,
            Category::Reference,
            "Shared index diagnostics exceeded the configured output limit",
        );
        marker.details = Some(Map::from_iter([("limit".to_string(), json!(INDEX_DIAGNOSTIC_LIMIT))]));
        if let Some(last) = self.diagnostics.last_mut() {
            *last = marker;
        }
        self.truncated = true;
    }

    fn has_kind(&self, kind: SymbolKind) -> bool {
        self.skipped_kinds.contains(&kind)
    }

    /// `recordSourceCoverage`: `false` when a ceiling stopped the read of the file.
    fn record(&mut self, file: &SourceFile, text: &Text<'_>, retained: &[SourceDiagnostic], limits: &[&SourceDiagnostic]) -> bool {
        if !limits.is_empty() {
            self.skip(file, text, limits);
            return false;
        }
        if matches!(file.root_kind, RootKind::Mod | RootKind::Fixture) && !file.shadowed {
            for diagnostic in retained.iter().filter_map(|diagnostic| text.diagnostic(diagnostic)) {
                self.add(diagnostic);
            }
        }
        true
    }

    fn skip(&mut self, file: &SourceFile, text: &Text<'_>, limits: &[&SourceDiagnostic]) {
        if file.shadowed || self.skipped_paths.contains(&file.display_path) {
            return;
        }
        let mut kinds = possible_symbol_kinds_of(&file.relative_path.replace('\\', "/").to_lowercase(), false);
        kinds.sort_by(|left, right| compare_code_units(left.as_str(), right.as_str()));
        if kinds.is_empty() {
            return;
        }
        self.skipped_paths.insert(file.display_path.clone());
        self.complete = false;
        self.skipped_count += 1;
        let mut reasons: Vec<&str> = limits.iter().map(|diagnostic| diagnostic.code).collect();
        reasons.sort_unstable();
        reasons.dedup();
        for kind in &kinds {
            if !self.skipped_kinds.contains(kind) {
                self.skipped_kinds.push(*kind);
            }
        }
        if self.skipped_sources.len() >= INDEX_SKIPPED_SOURCE_SAMPLE_LIMIT {
            return;
        }
        let kind_names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
        self.skipped_sources.push(json!({
            "path": file.display_path,
            "relativePath": file.relative_path,
            "rootKind": file.root_kind.as_str(),
            "loadOrder": file.load_order,
            "sha256": file.sha256,
            "reasonCodes": reasons,
            "possibleSymbolKinds": kind_names,
        }));
        let mut diagnostic = Diagnostic::new(
            "INDEX_SOURCE_SKIPPED_LIMIT",
            Severity::Warning,
            Category::Reference,
            format!("Shared inventory skipped {} because it exceeds a source parsing limit", file.display_path),
        );
        diagnostic.location = limits.iter().filter_map(|limit| text.diagnostic(limit)).find_map(|limit| limit.location);
        diagnostic.details = Some(Map::from_iter([
            ("path".to_string(), json!(file.display_path)),
            ("reasonCodes".to_string(), json!(reasons)),
            ("possibleSymbolKinds".to_string(), json!(kind_names)),
        ]));
        self.add(diagnostic);
    }
}

const COLLECTOR_MAXIMUM: usize = 2_000;

/// `DiagnosticCollector` with the graph's ceiling and truncation entry.
#[derive(Default)]
struct Collector {
    items: Vec<Diagnostic>,
    dropped: u64,
    by_severity: BTreeMap<&'static str, u64>,
    by_code: BTreeMap<String, u64>,
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Blocker => "blocker",
    }
}

impl Collector {
    fn push(&mut self, diagnostic: Diagnostic) {
        if self.items.len() < COLLECTOR_MAXIMUM - 1 {
            self.items.push(diagnostic);
            return;
        }
        let replacement = if diagnostic.severity.blocks() { self.items.iter().rposition(|item| !item.severity.blocks()) } else { None };
        let dropped = match replacement {
            Some(at) => std::mem::replace(&mut self.items[at], diagnostic),
            None => diagnostic,
        };
        self.dropped += 1;
        *self.by_severity.entry(severity_name(dropped.severity)).or_default() += 1;
        *self.by_code.entry(dropped.code).or_default() += 1;
    }

    fn values(mut self) -> Vec<Diagnostic> {
        if self.dropped == 0 {
            return self.items;
        }
        let hard = self.by_severity.contains_key("error") || self.by_severity.contains_key("blocker");
        let mut marker = Diagnostic::new(
            "GUI_GRAPH_DIAGNOSTICS_TRUNCATED",
            if hard { Severity::Blocker } else { Severity::Info },
            Category::Layout,
            "GUI source graph diagnostics exceeded the fixed global result ceiling",
        );
        marker.details = Some(Map::from_iter([
            ("retained".to_string(), json!(self.items.len())),
            ("dropped".to_string(), json!(self.dropped)),
            ("maximum".to_string(), json!(COLLECTOR_MAXIMUM)),
            ("droppedBySeverity".to_string(), json!(self.by_severity)),
            ("droppedByCode".to_string(), json!(self.by_code)),
        ]));
        self.items.push(marker);
        self.items
    }
}

/// The `fontfiles` sets of `gfx/fonts/*.font`: set name in lower case to its groups. A later file
/// in load order replaces a set of the same name.
pub fn font_file_group_sets(files: &[&SourceFile]) -> HashMap<String, Vec<GuiFontFileGroup>> {
    let mut font_files: Vec<&SourceFile> = files
        .iter()
        .copied()
        .filter(|file| {
            let lower = file.relative_path.to_lowercase();
            lower.strip_prefix("gfx/fonts/").is_some_and(|name| name.len() > ".font".len() && !name.contains('/') && name.ends_with(".font"))
        })
        .collect();
    font_files.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.relative_path, &b.relative_path)));
    let mut sets = HashMap::new();
    for file in font_files {
        let (text, lossy) = decode(&file.bytes);
        let loss = if lossy { windows_1252_loss(&file.bytes) } else { None };
        let document = parse_clausewitz_detailed(&text, file.bytes.len(), loss.as_ref());
        for set in document.root.child_blocks("fontfiles") {
            let Some(name) = first_scalar_ci(set, &["name"]) else { continue };
            let groups = set
                .child_blocks("group")
                .map(|group| GuiFontFileGroup {
                    languages: child_scalar_lists(group, "languages"),
                    files: child_scalar_lists(group, "files").iter().map(|value| normalize_font_path(value)).collect(),
                })
                .collect();
            sets.insert(name.to_lowercase(), groups);
        }
    }
    sets
}

fn normalize_font_path(value: &str) -> String {
    value.replace('\\', "/").split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("/")
}

/// The metric fields of a `truetypefont` entry or of its `language_override`.
fn true_type_style(block: &Block<'_>) -> GuiFontLanguageOverride {
    GuiFontLanguageOverride {
        languages: Vec::new(),
        size: number_scalar(block, &["size"]).filter(|size| *size > 0.0),
        line_height: number_scalar(block, &["line_height"]).filter(|height| *height > 0.0),
        baseline: number_scalar(block, &["baseline"]),
        antialias: bool_scalar(block, &["antialias"]),
        colour: colour_from(block, &["color", "colour"]),
        border_colour: colour_from(block, &["border_color", "borderColor", "border_colour"]),
    }
}

struct PendingDecision {
    from: String,
    target: String,
    location: SourceLocation,
}

#[derive(Default)]
struct Builder {
    graph: Graph,
    elements: Vec<GuiElementDefinition>,
    sprites: Vec<GuiSpriteDefinition>,
    fonts: Vec<GuiFontDefinition>,
    text_colours: BTreeMap<String, String>,
    scripted_guis: Vec<ScriptedGuiDefinition>,
    animation_sources: Vec<GuiAnimationSourceManifest>,
    scripted_localisation: Vec<GuiScriptedLocalisationDefinition>,
    localisation: Vec<GuiLocalisationValue>,
    pending_decisions: Vec<PendingDecision>,
}

struct ElementWalk<'w, 't> {
    text: &'w Text<'t>,
    constants: Constants,
    file_node: &'w str,
    order: i64,
}

impl Builder {
    fn index_elements(&mut self, root: &Block<'_>, text: &Text<'_>, file_node: &str) -> Result<(), GuiError> {
        let first = self.elements.len();
        let mut walk = ElementWalk { text, constants: constants_for(root), file_node, order: 0 };
        self.walk_elements(&mut walk, root, None, None)?;
        let by_id: HashMap<String, usize> = (first..self.elements.len()).map(|index| (self.elements[index].id.clone(), index)).collect();
        for index in first..self.elements.len() {
            let Some(parent) = self.elements[index].parent_id.as_ref().and_then(|id| by_id.get(id)).copied() else { continue };
            let id = self.elements[index].id.clone();
            add_domain_entry(&mut self.elements[parent].child_ids, id, "element child", GUI_GRAPH_MAX_ELEMENTS)?;
        }
        Ok(())
    }

    fn walk_elements(&mut self, walk: &mut ElementWalk<'_, '_>, block: &Block<'_>, parent_id: Option<&str>, parent_type: Option<&str>) -> Result<(), GuiError> {
        for assignment in block.assignments() {
            let Some(value) = as_block(&assignment.value) else { continue };
            if !is_gui_element(assignment, parent_type) {
                self.walk_elements(walk, value, parent_id, None)?;
                continue;
            }
            let Some(name) = value.first_scalar("name").map(|scalar| scalar.value.to_string()) else { continue };
            walk.order += 1;
            let element_type = assignment.key.value.to_string();
            let path = walk.text.display;
            let id = deterministic_id("gui_element", &json!({ "sourcePath": path, "name": name, "definitionOrder": walk.order }));
            let location = walk.text.assignment_location(assignment, &name);
            let mut unsupported: Vec<String> = value
                .assignments()
                .filter(|child| !is_gui_element(child, Some(&element_type)))
                .map(|child| child.key.value.to_string())
                .filter(|key| gui_element_attribute_fidelity(key, Some(&element_type)) == AttributeFidelity::Unsupported)
                .collect();
            unsupported.sort_by(|a, b| compare_code_units(a, b));
            let element = GuiElementDefinition {
                id: id.clone(),
                source_owner_id: None,
                name: name.clone(),
                element_type: element_type.clone(),
                source_path: path.to_string(),
                location: Some(location.clone()),
                parent_id: parent_id.map(str::to_string),
                child_ids: Vec::new(),
                attributes: attributes_of(block_value(value, &walk.constants)),
                unsupported_attributes: unsupported.clone(),
                raw_source: walk.text.raw_assignment(assignment),
                definition_order: walk.order,
            };
            add_domain_entry(&mut self.elements, element, "element", GUI_GRAPH_MAX_ELEMENTS)?;
            let node = metadata([("elementType", json!(element_type)), ("definitionOrder", json!(walk.order)), ("unsupportedAttributes", json!(unsupported))]);
            self.graph.node(id.clone(), "gui_element", &name, path, Some(location.clone()), node)?;
            self.graph.contains(parent_id.unwrap_or(walk.file_node), &id, Some(&location))?;
            if let Some(parent) = parent_id {
                self.graph.edge("parent", &id, parent, true, BTreeMap::new(), Some(&location))?;
            }
            self.walk_elements(walk, value, Some(&id), Some(&element_type))?;
        }
        Ok(())
    }

    fn index_sprites_and_fonts(
        &mut self,
        block: &Block<'_>,
        text: &Text<'_>,
        file_node: &str,
        font_sets: &HashMap<String, Vec<GuiFontFileGroup>>,
    ) -> Result<(), GuiError> {
        for assignment in block.assignments() {
            let Some(child) = as_block(&assignment.value) else { continue };
            let kind = assignment.key.value.to_lowercase();
            if SPRITE_TYPES.contains(&kind.as_str()) {
                self.index_sprite(assignment, child, &kind, text, file_node)?;
            } else if matches!(kind.as_str(), "bitmapfont" | "bitmapfont_override" | "truetypefont") {
                self.index_font(assignment, child, &kind, text, file_node, font_sets)?;
            }
            if kind == "bitmapfonts" {
                self.text_colours.extend(text_colours_from(child));
            }
            self.index_sprites_and_fonts(child, text, file_node, font_sets)?;
        }
        Ok(())
    }

    fn index_sprite(&mut self, assignment: &Assignment<'_>, child: &Block<'_>, kind: &str, text: &Text<'_>, file_node: &str) -> Result<(), GuiError> {
        let Some(name) = owned_scalar_ci(child, &["name"]) else { return Ok(()) };
        let path = text.display;
        let id = deterministic_id("gui_sprite", &json!({ "path": path, "name": name }));
        let location = text.assignment_location(assignment, &name);
        let shader_features: Vec<String> = child
            .assignments()
            .filter(|feature| {
                let key = feature.key.value.to_lowercase();
                matches!(key.as_str(), "animation" | "masking_texture" | "maskingtexture" | "shader_defines")
                    && match &feature.value {
                        Node::Block(_) => true,
                        Node::Scalar(value) => !matches!(value.value.to_lowercase().as_str(), "no" | "false" | "0"),
                    }
            })
            .map(|feature| feature.key.value.to_string())
            .collect();
        let definition = GuiSpriteDefinition {
            id: id.clone(),
            name: name.clone(),
            source_path: path.to_string(),
            location: Some(location.clone()),
            sprite_type: assignment.key.value.to_string(),
            texture_path: owned_scalar_ci(child, &["texturefile", "textureFile", "textureFile1"]),
            texture_path2: owned_scalar_ci(child, &["textureFile2"]),
            primary_colour: colour_from(child, &["color", "colour"]),
            secondary_colour: colour_from(child, &["colortwo", "colourtwo"]),
            frame_count: number_scalar(child, &["noOfFrames", "noofframes"]).unwrap_or(1.0).trunc() as u32,
            frame_animated: kind == "frameanimatedspritetype",
            animation_rate_fps: number_scalar(child, &["animation_rate_fps"]),
            looping: bool_scalar(child, &["looping"]),
            play_on_show: bool_scalar(child, &["play_on_show"]),
            pause_on_loop: number_scalar(child, &["pause_on_loop"]),
            effect_file: owned_scalar_ci(child, &["effectFile"]),
            shader_features: (!shader_features.is_empty()).then_some(shader_features),
            static_fallback: owned_scalar_ci(child, &["static_fallback", "staticFallback"]),
            declared_size: size_from(child),
            border_size: nested_size_from(child, "borderSize"),
            tiling_center: bool_scalar(child, &["tilingCenter"]),
            horizontal: bool_scalar(child, &["horizontal"]),
            steps: number_scalar(child, &["steps"]).map(f64::trunc),
            raw_source: text.raw_assignment(assignment),
        };
        let mut node = metadata([
            ("spriteType", json!(definition.sprite_type)),
            ("frameCount", json!(definition.frame_count)),
            ("frameAnimated", json!(definition.frame_animated)),
        ]);
        put(&mut node, "borderSize", definition.border_size.as_ref());
        put(&mut node, "tilingCenter", definition.tiling_center.as_ref());
        put(&mut node, "horizontal", definition.horizontal.as_ref());
        put(&mut node, "steps", definition.steps.as_ref());
        put(&mut node, "animationRateFps", definition.animation_rate_fps.as_ref());
        add_domain_entry(&mut self.sprites, definition, "sprite", GUI_GRAPH_MAX_NODES)?;
        self.graph.node(id.clone(), "sprite", &name, path, Some(location.clone()), node)?;
        self.graph.contains(file_node, &id, Some(&location))
    }

    fn index_font(
        &mut self,
        assignment: &Assignment<'_>,
        child: &Block<'_>,
        entry: &str,
        text: &Text<'_>,
        file_node: &str,
        font_sets: &HashMap<String, Vec<GuiFontFileGroup>>,
    ) -> Result<(), GuiError> {
        let Some(name) = owned_scalar_ci(child, &["name"]) else { return Ok(()) };
        // A `truetypefont` names a `fontfiles` set and sets its pixel size; a `bitmapfont` lists
        // its `.fnt` files itself.
        let truetype = entry == "truetypefont";
        let set_name = if truetype { owned_scalar_ci(child, &["fontfiles"]) } else { None };
        let size = if truetype { number_scalar(child, &["size"]).filter(|size| *size > 0.0) } else { None };
        let groups = if truetype { font_sets.get(&set_name.as_deref().unwrap_or("").to_lowercase()) } else { None };
        let style = if truetype { true_type_style(child) } else { GuiFontLanguageOverride::default() };
        let overrides: Vec<GuiFontLanguageOverride> = if truetype {
            child
                .child_blocks("language_override")
                .map(|block| GuiFontLanguageOverride { languages: child_scalar_lists(block, "languages"), ..true_type_style(block) })
                .collect()
        } else {
            Vec::new()
        };
        // The English files by default; the asset catalog picks the group of its language.
        let asset_paths: Vec<String> = if truetype {
            font_files_for_language(groups.map_or(&[][..], Vec::as_slice), "l_english")
        } else {
            owned_scalar_ci(child, &["path"]).into_iter().chain(child_scalar_lists(child, "fontfiles")).collect()
        };
        let languages = child_scalar_lists(child, "languages");
        let colour = colour_from(child, &["color", "colour"]);
        let border_colour = colour_from(child, &["border_color", "borderColor", "border_colour"]);
        let text_colours = text_colours_from(child);
        let text_colours = (!text_colours.is_empty()).then_some(text_colours);
        let is_override = entry == "bitmapfont_override";
        let path = text.display;
        let kind = if truetype { "truetypefont" } else { "bitmapfont" };
        let id =
            deterministic_id("gui_font", &json!({ "path": path, "name": name, "override": is_override, "languages": languages, "assetPaths": asset_paths }));
        let location = text.assignment_location(assignment, &name);
        let mut node = metadata([("kind", json!(kind)), ("override", json!(is_override)), ("languages", json!(languages)), ("assetPaths", json!(asset_paths))]);
        put(&mut node, "colour", colour.as_ref());
        put(&mut node, "borderColour", border_colour.as_ref());
        put(&mut node, "textColours", text_colours.as_ref());
        let font = GuiFontDefinition {
            id: id.clone(),
            name: name.clone(),
            source_path: path.to_string(),
            location: Some(location.clone()),
            kind: kind.to_string(),
            is_override,
            languages,
            asset_paths,
            size: style.size.or(size),
            colour: colour.or(style.colour),
            border_colour: border_colour.or(style.border_colour),
            text_colours,
            raw_source: Some(text.raw_assignment(assignment)),
            font_files: set_name,
            font_file_groups: groups.cloned(),
            line_height: style.line_height,
            baseline: style.baseline,
            antialias: style.antialias,
            language_overrides: (!overrides.is_empty()).then_some(overrides),
        };
        add_domain_entry(&mut self.fonts, font, "font", GUI_GRAPH_MAX_NODES)?;
        self.graph.node(id.clone(), "font", &name, path, Some(location.clone()), node)?;
        self.graph.contains(file_node, &id, Some(&location))
    }
}

/// `actionElementName`: the element a scripted GUI action belongs to.
fn action_element_name(action: &str) -> &str {
    let strip_click = |value: &str, tail: &str| -> Option<usize> {
        let mut longest = None;
        for modifier in ["alt_", "control_", "shift_", ""] {
            for side in ["left_", "right_", ""] {
                let suffix = format!("_{modifier}{side}{tail}");
                if value.ends_with(&suffix) {
                    longest = longest.max(Some(suffix.len()));
                }
            }
        }
        longest
    };
    let mut name = action;
    for tail in ["click_enabled", "click"] {
        if let Some(length) = strip_click(name, tail) {
            name = &name[..name.len() - length];
        }
    }
    name.strip_suffix("_visible").or_else(|| name.strip_suffix("_enabled")).unwrap_or(name)
}

fn named_assignments<'b, 'a>(block: &'b Block<'a>, key: &str) -> Vec<&'b Assignment<'a>> {
    let mut found = Vec::new();
    for assignment in block.assignments() {
        if assignment.key.value == key
            && let Some(child) = as_block(&assignment.value)
        {
            found.extend(child.assignments());
        }
    }
    found
}

fn direct_effect_costs(block: &Block<'_>) -> BTreeMap<String, f64> {
    let mut costs = BTreeMap::new();
    for assignment in block.assignments() {
        let resource = match assignment.key.value.as_ref() {
            "add_political_power" => "pol_power",
            "add_command_power" => "command_power",
            "add_manpower" => "manpower",
            "add_stability" => "stability",
            "add_war_support" => "war_support",
            _ => continue,
        };
        let Node::Scalar(scalar) = &assignment.value else { continue };
        let value = js_parse_number(&scalar.value);
        if !value.is_finite() || value >= 0.0 {
            continue;
        }
        *costs.entry(resource.to_string()).or_insert(0.0) -= value;
    }
    costs
}

fn constant_trigger_result(value: &Node<'_>) -> Option<bool> {
    let mut entries = as_block(value)?.assignments();
    let (Some(only), None) = (entries.next(), entries.next()) else { return None };
    if !only.key.value.eq_ignore_ascii_case("always") {
        return None;
    }
    let Node::Scalar(result) = &only.value else { return None };
    match result.value.to_lowercase().as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn scripted_property(property: &Assignment<'_>, constants: &Constants, text: &Text<'_>) -> ScriptedGuiPropertyDefinition {
    ScriptedGuiPropertyDefinition {
        element_name: property.key.value.to_string(),
        attributes: as_block(&property.value).map(|block| attributes_of(block_value(block, constants))).unwrap_or_default(),
        raw_source: text.raw_assignment(property),
        location: Some(text.assignment_location(property, &property.key.value)),
    }
}

impl Builder {
    fn action_nodes(&mut self, gui_id: &str, gui_name: &str, path: &str, effect: bool, actions: &[String]) -> Result<(), GuiError> {
        for action in actions {
            let (prefix, field, kind) = if effect { ("gui_effect", "effect", "scripted_effect") } else { ("gui_trigger", "trigger", "scripted_trigger") };
            let mut key = Map::new();
            key.insert("id".into(), json!(gui_id));
            key.insert(field.into(), json!(action));
            let id = deterministic_id(prefix, &Value::Object(key));
            let node = metadata([("scriptedGui", json!(gui_name)), ("element", json!(action_element_name(action)))]);
            self.graph.node(id.clone(), kind, action, path, None, node)?;
            self.graph.contains(gui_id, &id, None)?;
        }
        Ok(())
    }

    fn index_focus_inlays(&mut self, root: &Block<'_>, text: &Text<'_>, file_node: &str) -> Result<(), GuiError> {
        let constants = constants_for(root);
        for assignment in root.assignments() {
            let Some(block) = as_block(&assignment.value) else { continue };
            let Some(window_name) = owned_scalar_ci(block, &["window_name"]) else { continue };
            let name = assignment.key.value.to_string();
            let path = text.display;
            let id = deterministic_id("scripted_gui", &json!({ "path": path, "name": name }));
            let location = text.assignment_location(assignment, &name);
            let images: Vec<ScriptedGuiImageDefinition> = named_assignments(block, "scripted_images")
                .into_iter()
                .filter_map(|image| {
                    let choices = as_block(&image.value)?;
                    Some(ScriptedGuiImageDefinition {
                        element_name: image.key.value.to_string(),
                        location: Some(text.assignment_location(image, &image.key.value)),
                        choices: choices
                            .assignments()
                            .map(|choice| ScriptedGuiImageChoice {
                                sprite_name: choice.key.value.to_string(),
                                condition_expression: match &choice.value {
                                    Node::Block(condition) => text.raw_block(condition),
                                    Node::Scalar(value) => format!("{{ always = {} }}", value.value),
                                },
                                location: Some(text.assignment_location(choice, &choice.key.value)),
                            })
                            .collect(),
                    })
                })
                .collect();
            let mut triggers = Vec::new();
            let mut effects = Vec::new();
            for button in named_assignments(block, "scripted_buttons") {
                let Some(body) = as_block(&button.value) else { continue };
                let element_name = button.key.value.to_string();
                if let Some(available) = body.child_blocks("available").next() {
                    let trigger_name = format!("{element_name}_click_enabled");
                    let mut entries = available.assignments();
                    let constant_result = match (entries.next(), entries.next()) {
                        (Some(only), None) if only.key.value.eq_ignore_ascii_case("always") => match &only.value {
                            Node::Scalar(value) if value.value.eq_ignore_ascii_case("yes") => Some(true),
                            Node::Scalar(value) if value.value.eq_ignore_ascii_case("no") => Some(false),
                            _ => None,
                        },
                        _ => None,
                    };
                    triggers.push(ScriptedGuiTriggerDefinition {
                        raw_source: format!("{trigger_name} = {}", text.raw_block(available)),
                        name: trigger_name,
                        element_name: element_name.clone(),
                        constant_result,
                        condition_expression: Some(text.raw_block(available)),
                        location: Some(text.assignment_location(button, &element_name)),
                    });
                }
                if let Some(effect) = body.child_blocks("click_effect").next() {
                    effects.push(ScriptedGuiEffectDefinition {
                        name: format!("{element_name}_click"),
                        costs: direct_effect_costs(effect),
                        raw_source: text.raw_block(effect),
                        location: Some(text.assignment_location(button, &element_name)),
                        element_name,
                    });
                }
            }
            let property_definitions: Vec<ScriptedGuiPropertyDefinition> =
                named_assignments(block, "scripted_progressbars").into_iter().map(|bar| scripted_property(bar, &constants, text)).collect();
            let mut properties: Vec<String> = Vec::new();
            for element in images.iter().map(|image| &image.element_name).chain(property_definitions.iter().map(|bar| &bar.element_name)) {
                if !properties.contains(element) {
                    properties.push(element.clone());
                }
            }
            let internal = bool_scalar(block, &["internal"]).unwrap_or(false);
            let effect_names: Vec<String> = effects.iter().map(|effect| effect.name.clone()).collect();
            let trigger_names: Vec<String> = triggers.iter().map(|trigger| trigger.name.clone()).collect();
            let definition = ScriptedGuiDefinition {
                id: id.clone(),
                name: name.clone(),
                source_path: path.to_string(),
                location: Some(location.clone()),
                context_type: Some("country_context".to_string()),
                window_name: Some(window_name.clone()),
                parent_window_token: None,
                parent_window_name: None,
                parent_scripted_gui: None,
                visible_expression: block.child_blocks("visible").next().map(|visible| text.raw_block(visible)),
                effects: effect_names.clone(),
                effect_definitions: effects,
                triggers: trigger_names.clone(),
                trigger_definitions: triggers,
                properties,
                property_definitions,
                dynamic_lists: Vec::new(),
                dynamic_list_definitions: Vec::new(),
                ai_weights: Vec::new(),
                ai_enabled: false,
                raw_source: text.raw_assignment(assignment),
                interface_kind: Some("focus-inlay".to_string()),
                internal: Some(internal),
                image_definitions: Some(images),
            };
            add_domain_entry(&mut self.scripted_guis, definition, "focus inlay", GUI_GRAPH_MAX_NODES)?;
            let node = metadata([("interfaceKind", json!("focus-inlay")), ("internal", json!(internal)), ("windowName", json!(window_name))]);
            self.graph.node(id.clone(), "scripted_gui", &name, path, Some(location.clone()), node)?;
            self.graph.contains(file_node, &id, Some(&location))?;
            self.action_nodes(&id, &name, path, true, &effect_names)?;
            self.action_nodes(&id, &name, path, false, &trigger_names)?;
        }
        Ok(())
    }

    fn index_scripted_guis(&mut self, root: &Block<'_>, text: &Text<'_>, file_node: &str) -> Result<(), GuiError> {
        let constants = constants_for(root);
        for container in root.child_blocks("scripted_gui") {
            for assignment in container.assignments() {
                let Some(block) = as_block(&assignment.value) else { continue };
                self.index_scripted_gui(assignment, block, &constants, text, file_node)?;
            }
        }
        Ok(())
    }

    fn index_scripted_gui(
        &mut self,
        assignment: &Assignment<'_>,
        block: &Block<'_>,
        constants: &Constants,
        text: &Text<'_>,
        file_node: &str,
    ) -> Result<(), GuiError> {
        let name = assignment.key.value.to_string();
        let path = text.display;
        let id = deterministic_id("scripted_gui", &json!({ "path": path, "name": name }));
        let mut effect_definitions: Vec<ScriptedGuiEffectDefinition> = named_assignments(block, "effects")
            .into_iter()
            .map(|effect| ScriptedGuiEffectDefinition {
                name: effect.key.value.to_string(),
                element_name: action_element_name(&effect.key.value).to_string(),
                costs: as_block(&effect.value).map(direct_effect_costs).unwrap_or_default(),
                raw_source: text.raw_assignment(effect),
                location: Some(text.assignment_location(effect, &effect.key.value)),
            })
            .collect();
        let mut trigger_definitions: Vec<ScriptedGuiTriggerDefinition> = named_assignments(block, "triggers")
            .into_iter()
            .map(|trigger| ScriptedGuiTriggerDefinition {
                name: trigger.key.value.to_string(),
                element_name: action_element_name(&trigger.key.value).to_string(),
                constant_result: constant_trigger_result(&trigger.value),
                raw_source: text.raw_assignment(trigger),
                condition_expression: Some(text.raw_value(&trigger.value)),
                location: Some(text.assignment_location(trigger, &trigger.key.value)),
            })
            .collect();
        let property_assignments = named_assignments(block, "properties");
        let mut properties: Vec<String> = property_assignments.iter().map(|property| property.key.value.to_string()).collect();
        let mut property_definitions: Vec<ScriptedGuiPropertyDefinition> =
            property_assignments.into_iter().map(|property| scripted_property(property, constants, text)).collect();
        let mut dynamic_list_definitions: Vec<ScriptedGuiDynamicListDefinition> = named_assignments(block, "dynamic_lists")
            .into_iter()
            .map(|list| {
                let body = as_block(&list.value);
                ScriptedGuiDynamicListDefinition {
                    name: list.key.value.to_string(),
                    entry_container: body.and_then(|body| owned_scalar_ci(body, &["entry_container"])),
                    country_scope_entry_container: body.and_then(|body| owned_scalar_ci(body, &["country_scope_entry_container"])),
                    raw_source: text.raw_assignment(list),
                    location: Some(text.assignment_location(list, &list.key.value)),
                }
            })
            .collect();
        let mut ai_weights: Vec<String> = named_assignments(block, "ai_weights").into_iter().map(|weight| weight.key.value.to_string()).collect();
        let mut effects: Vec<String> = effect_definitions.iter().map(|effect| effect.name.clone()).collect();
        let mut triggers: Vec<String> = trigger_definitions.iter().map(|trigger| trigger.name.clone()).collect();
        let mut dynamic_lists: Vec<String> = dynamic_list_definitions.iter().map(|list| list.name.clone()).collect();
        for names in [&mut effects, &mut triggers, &mut properties, &mut dynamic_lists, &mut ai_weights] {
            names.sort_by(|a, b| compare_code_units(a, b));
        }
        effect_definitions.sort_by(|a, b| compare_code_units(&a.name, &b.name));
        trigger_definitions.sort_by(|a, b| compare_code_units(&a.name, &b.name));
        property_definitions.sort_by(|a, b| compare_code_units(&a.element_name, &b.element_name));
        dynamic_list_definitions.sort_by(|a, b| compare_code_units(&a.name, &b.name));
        let context_type = owned_scalar_ci(block, &["context_type"]);
        let location = text.assignment_location(assignment, &name);
        let definition = ScriptedGuiDefinition {
            id: id.clone(),
            name: name.clone(),
            source_path: path.to_string(),
            location: Some(location.clone()),
            context_type: context_type.clone(),
            window_name: owned_scalar_ci(block, &["window_name"]),
            parent_window_token: owned_scalar_ci(block, &["parent_window_token"]),
            parent_window_name: owned_scalar_ci(block, &["parent_window_window", "parent_window_name"]),
            parent_scripted_gui: owned_scalar_ci(block, &["parent_scripted_gui"]),
            visible_expression: block.child_blocks("visible").next().map(|visible| text.raw_block(visible)),
            effects: effects.clone(),
            effect_definitions,
            triggers: triggers.clone(),
            trigger_definitions,
            properties: properties.clone(),
            property_definitions,
            dynamic_lists: dynamic_lists.clone(),
            dynamic_list_definitions,
            ai_weights: ai_weights.clone(),
            ai_enabled: block.child_blocks("ai_enabled").next().is_some() || block.child_blocks("ai_check").next().is_some(),
            raw_source: text.raw_assignment(assignment),
            interface_kind: None,
            internal: None,
            image_definitions: None,
        };
        let constant_triggers: Vec<Value> = definition
            .trigger_definitions
            .iter()
            .filter_map(|trigger| {
                trigger.constant_result.map(|result| json!({ "trigger": trigger.name, "elementName": trigger.element_name, "constantResult": result }))
            })
            .collect();
        let mut containers: Vec<Value> = Vec::new();
        for list in &definition.dynamic_list_definitions {
            for (scope, container) in [("generic", &list.entry_container), ("country", &list.country_scope_entry_container)] {
                if let Some(container) = container {
                    containers.push(json!({ "dynamicList": list.name, "scope": scope, "container": container }));
                }
            }
        }
        let node = metadata([
            ("effects", json!(effects)),
            ("triggers", json!(triggers)),
            ("constantTriggers", Value::Array(constant_triggers)),
            ("properties", json!(properties)),
            ("dynamicLists", json!(dynamic_lists)),
            ("dynamicListEntryContainers", Value::Array(containers)),
            ("aiWeights", json!(ai_weights)),
            ("aiEnabled", json!(definition.ai_enabled)),
        ]);
        add_domain_entry(&mut self.scripted_guis, definition, "scripted GUI", GUI_GRAPH_MAX_NODES)?;
        self.graph.node(id.clone(), "scripted_gui", &name, path, Some(location.clone()), node)?;
        self.graph.contains(file_node, &id, Some(&location))?;
        if let Some(context_type) = context_type {
            let target = deterministic_id("gui_context", &json!(context_type));
            if !self.graph.node_ids.contains(&target) {
                self.graph.node(target.clone(), "context", &context_type, path, None, BTreeMap::new())?;
            }
            self.graph.edge("context", &id, &target, true, BTreeMap::new(), Some(&location))?;
        }
        self.action_nodes(&id, &name, path, true, &effects)?;
        self.action_nodes(&id, &name, path, false, &triggers)
    }

    fn index_animation_manifest(&mut self, file: &SourceFile, file_node: &str, diagnostics: &mut Collector) -> Result<(), GuiError> {
        let source = String::from_utf8_lossy(&file.bytes);
        let text = Text::new(&file.display_path, &source);
        let location = text.location(0, source.len() as u32, None);
        let invalid = |message: String| {
            let mut diagnostic = Diagnostic::new("GUI_ANIMATION_SOURCE_MANIFEST_INVALID", Severity::Error, Category::Syntax, message);
            diagnostic.location = Some(location.clone());
            diagnostic
        };
        let value: Value = match serde_json::from_str(&source) {
            Ok(value) => value,
            Err(error) => {
                diagnostics.push(invalid(format!("Animation source manifest is not valid JSON: {error}")));
                return Ok(());
            }
        };
        let parsed = match parse_animation_manifest(&value) {
            Ok(parsed) => parsed,
            Err(error) => {
                diagnostics.push(invalid(format!("Animation source manifest does not match schema v1: {}", error.message)));
                return Ok(());
            }
        };
        let id = deterministic_id("gui_animation_source_manifest", &json!({ "path": file.display_path, "sprite": parsed.sprite }));
        let Value::Object(document) = value else { return Ok(()) };
        let manifest = GuiAnimationSourceManifest {
            id: id.clone(),
            source_path: file.display_path.clone(),
            relative_path: file.relative_path.clone(),
            location: Some(location.clone()),
            document,
        };
        add_domain_entry(&mut self.animation_sources, manifest, "animation source manifest", GUI_GRAPH_MAX_NODES)?;
        let node = metadata([
            ("schemaVersion", json!(parsed.schema_version)),
            ("projectOwned", json!(parsed.project_owned)),
            ("sheet", json!(parsed.sheet.path)),
            ("frameCount", json!(parsed.source_frames.len())),
        ]);
        self.graph.node(id.clone(), "animation_source_manifest", &parsed.sprite, &file.display_path, Some(location.clone()), node)?;
        self.graph.contains(file_node, &id, Some(&location))
    }

    fn link_animation_sources(&mut self, texture_nodes: &HashMap<String, String>, frame_nodes: &HashMap<String, String>) -> Result<(), GuiError> {
        let sprites_by_name: HashMap<String, &str> = self.sprites.iter().map(|sprite| (sprite.name.to_lowercase(), sprite.id.as_str())).collect();
        for manifest in &self.animation_sources {
            let Ok(document) = parse_animation_manifest(&Value::Object(manifest.document.clone())) else { continue };
            let location = manifest.location.as_ref();
            let sprite = sprites_by_name.get(&document.sprite.to_lowercase());
            let target = sprite.map_or_else(|| format!("sprite:{}", document.sprite), |id| id.to_string());
            let data = metadata([("sprite", json!(document.sprite))]);
            self.graph.edge("animation_provenance", &target, &manifest.id, sprite.is_some(), data, location)?;
            let normalized = normalize_asset_path(&document.sheet.path);
            let sheet = texture_nodes.get(&normalized);
            let target = sheet.cloned().unwrap_or_else(|| format!("texture:{normalized}"));
            let data = metadata([("texturePath", json!(document.sheet.path))]);
            self.graph.edge("animation_sheet", &manifest.id, &target, sheet.is_some(), data, location)?;
            for frame in &document.source_frames {
                let normalized = normalize_asset_path(&frame.path);
                let found = frame_nodes.get(&normalized);
                let target = found.cloned().unwrap_or_else(|| format!("animation_source_frame:{normalized}"));
                let data = metadata([("texturePath", json!(frame.path))]);
                self.graph.edge("animation_source_frame", &manifest.id, &target, found.is_some(), data, location)?;
            }
        }
        Ok(())
    }

    fn index_scripted_localisation(&mut self, root: &Block<'_>, text: &Text<'_>, file_node: &str) -> Result<(), GuiError> {
        for assignment in root.assignments().filter(|assignment| assignment.key.value == "defined_text") {
            let Some(block) = as_block(&assignment.value) else { continue };
            let Some(name) = block.first_scalar("name").map(|scalar| scalar.value.to_string()) else { continue };
            let choices: Vec<GuiScriptedLocalisationChoice> = block
                .child_blocks("text")
                .filter_map(|choice| {
                    let localisation_key = owned_scalar_ci(choice, &["localisation_key", "localization_key"])?;
                    Some(GuiScriptedLocalisationChoice {
                        localisation_key,
                        trigger_expression: choice.child_blocks("trigger").next().map(|trigger| text.raw_block(trigger)),
                        raw_source: text.raw_block(choice),
                    })
                })
                .collect();
            let mut keys: Vec<String> = choices.iter().map(|choice| choice.localisation_key.clone()).collect();
            keys.sort_by(|a, b| compare_code_units(a, b));
            let path = text.display;
            let id = deterministic_id("scripted_localisation", &json!({ "path": path, "name": name }));
            let location = text.assignment_location(assignment, &name);
            let summaries: Vec<Value> = choices
                .iter()
                .map(|choice| {
                    let mut summary = metadata([("localisationKey", json!(choice.localisation_key))]);
                    put(&mut summary, "triggerExpression", choice.trigger_expression.as_ref());
                    json!(summary)
                })
                .collect();
            let node = metadata([("localisationKeys", json!(keys)), ("choices", Value::Array(summaries))]);
            let definition = GuiScriptedLocalisationDefinition {
                id: id.clone(),
                name: name.clone(),
                source_path: path.to_string(),
                location: Some(location.clone()),
                localisation_keys: keys,
                choices,
                raw_source: text.raw_assignment(assignment),
            };
            add_domain_entry(&mut self.scripted_localisation, definition, "scripted localisation", GUI_GRAPH_MAX_NODES)?;
            self.graph.node(id.clone(), "scripted_localisation", &name, path, Some(location.clone()), node)?;
            self.graph.contains(file_node, &id, Some(&location))?;
        }
        Ok(())
    }

    fn index_decision_entries(&mut self, block: &Block<'_>, file: &SourceFile, text: &Text<'_>, owner: Option<&str>) -> Result<(), GuiError> {
        for assignment in block.assignments() {
            if assignment.key.value == "scripted_gui"
                && let Node::Scalar(target) = &assignment.value
            {
                let category = owner.map_or_else(|| format!("{}:{}", file.display_path, text.positions.unit(assignment.key.start)), str::to_string);
                let id = deterministic_id("decision_category", &json!({ "path": file.display_path, "category": category }));
                let location = text.assignment_location(assignment, &category);
                if !self.graph.node_ids.contains(&id) {
                    self.graph.node(id.clone(), "decision_category", &category, &file.display_path, Some(location.clone()), BTreeMap::new())?;
                }
                add_domain_entry(
                    &mut self.pending_decisions,
                    PendingDecision { from: id, target: target.value.to_string(), location },
                    "pending decision edge",
                    GUI_GRAPH_MAX_EDGES,
                )?;
            }
            if let Some(child) = as_block(&assignment.value) {
                let next = child.first_scalar("id").map_or_else(|| assignment.key.value.to_string(), |scalar| scalar.value.to_string());
                self.index_decision_entries(child, file, text, Some(&next))?;
            }
        }
        Ok(())
    }
}

const LOCALISATION_ATTRIBUTES: [&str; 6] = ["text", "context_aware_text", "buttonText", "pdx_tooltip", "pdx_tooltip_delayed", "hint_tag"];

/// Clausewitz keys are case-insensitive: vanilla spells the button label `buttontext`.
fn localisation_attribute<'e>(attributes: &'e BTreeMap<String, Value>, name: &str) -> Option<&'e str> {
    attributes.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).and_then(|(_, value)| value.as_str())
}

/// `guiTextLooksLikeLocalisationKey`.
pub fn gui_text_looks_like_localisation_key(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && value.bytes().any(|b| b.is_ascii_alphabetic())
        && (value.contains('_') || value == value.to_uppercase())
}

/// A text that is not blank and not a `[...]` runtime expression.
fn is_static_reference(value: &str) -> bool {
    let trimmed = value.trim_matches(is_js_space);
    !trimmed.is_empty() && !(trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// The attribute value of the first key of `keys` that holds a non-blank string.
fn named_attribute<'e>(element: &'e GuiElementDefinition, keys: [&str; 2]) -> Option<&'e str> {
    keys.iter().filter_map(|key| element.attributes.get(*key)?.as_str()).find(|value| !value.trim_matches(is_js_space).is_empty())
}

impl Builder {
    fn referenced_localisation_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.scripted_localisation.iter().flat_map(|definition| definition.localisation_keys.iter().cloned()).collect();
        for element in &self.elements {
            for attribute in LOCALISATION_ATTRIBUTES {
                if let Some(value) = localisation_attribute(&element.attributes, attribute)
                    && is_static_reference(value)
                {
                    keys.push(value.to_string());
                }
            }
        }
        keys
    }

    fn link(&mut self, texture_nodes: &HashMap<String, String>, font_asset_nodes: &HashMap<String, String>) -> Result<(), GuiError> {
        let graph = &mut self.graph;
        let sprites_by_name: HashMap<String, &str> = self.sprites.iter().map(|sprite| (sprite.name.to_lowercase(), sprite.id.as_str())).collect();
        let declared = |font: &GuiFontDefinition| font.kind == "bitmapfont" || font.kind == "truetypefont";
        let mut fonts_by_name: HashMap<String, &GuiFontDefinition> = HashMap::new();
        for font in &self.fonts {
            let key = font.name.to_lowercase();
            let replace = fonts_by_name.get(&key).is_none_or(|existing| {
                (!declared(existing) && declared(font))
                    || (declared(existing) == declared(font)
                        && ((existing.is_override && !font.is_override) || (!existing.languages.is_empty() && font.languages.is_empty())))
            });
            if replace {
                fonts_by_name.insert(key, font);
            }
        }
        let mut ordered: Vec<&GuiElementDefinition> = self.elements.iter().collect();
        ordered.sort_by_key(|element| element.definition_order);
        let mut elements_by_name: HashMap<&str, &str> = HashMap::new();
        for element in ordered {
            elements_by_name.entry(element.name.as_str()).or_insert(element.id.as_str());
        }
        let scripted_by_name: HashMap<&str, &str> = self.scripted_guis.iter().map(|gui| (gui.name.as_str(), gui.id.as_str())).collect();
        let mut localisation_by_key: HashMap<&str, String> = HashMap::new();
        for entry in &self.localisation {
            if !localisation_by_key.contains_key(entry.key.as_str()) {
                localisation_by_key.insert(entry.key.as_str(), deterministic_id("gui_loc", &json!(entry)));
            }
        }
        let resolve = |found: Option<&&str>, prefix: &str, name: &str| found.map_or_else(|| format!("{prefix}:{name}"), |id| id.to_string());
        for definition in &self.scripted_localisation {
            for key in &definition.localisation_keys {
                let entry = localisation_by_key.get(key.as_str());
                // A key that names a sprite is a sprite reference picked at runtime.
                let sprite = if entry.is_none() { sprites_by_name.get(&key.to_lowercase()) } else { None };
                if let Some(sprite) = sprite {
                    let data = metadata([("spriteName", json!(key))]);
                    graph.edge("uses_sprite", &definition.id, sprite, true, data, definition.location.as_ref())?;
                    continue;
                }
                let target = entry.cloned().unwrap_or_else(|| format!("localisation:{key}"));
                let data = metadata([("key", json!(key))]);
                graph.edge("uses_localisation", &definition.id, &target, entry.is_some(), data, definition.location.as_ref())?;
            }
        }
        for sprite in &self.sprites {
            for (index, texture_path) in [&sprite.texture_path, &sprite.texture_path2].into_iter().enumerate() {
                let Some(texture_path) = texture_path else { continue };
                let texture = texture_node_for(texture_nodes, texture_path);
                let target = texture.cloned().unwrap_or_else(|| format!("texture:{}", normalize_asset_path(texture_path)));
                let data = metadata([("texturePath", json!(texture_path)), ("slot", json!(index + 1))]);
                graph.edge("uses_texture", &sprite.id, &target, texture.is_some(), data, sprite.location.as_ref())?;
            }
            let candidates = [sprite.static_fallback.clone(), Some(format!("{}_static", sprite.name)), Some(format!("{}_fallback", sprite.name))];
            let fallback = candidates.iter().flatten().find_map(|name| sprites_by_name.get(&name.to_lowercase()));
            if let Some(fallback) = fallback {
                graph.edge("static_fallback", &sprite.id, fallback, true, BTreeMap::new(), sprite.location.as_ref())?;
            } else if let Some(name) = &sprite.static_fallback {
                let data = metadata([("spriteName", json!(name))]);
                graph.edge("static_fallback", &sprite.id, &format!("sprite:{name}"), false, data, sprite.location.as_ref())?;
            }
        }
        for font in &self.fonts {
            for asset_path in &font.asset_paths {
                let normalized = normalize_asset_path(asset_path);
                let asset = ["", ".fnt", ".ttf", ".otf"].iter().find_map(|suffix| font_asset_nodes.get(&format!("{normalized}{suffix}")));
                let target = asset.cloned().unwrap_or_else(|| format!("font_asset:{normalized}"));
                let data = metadata([("assetPath", json!(asset_path))]);
                graph.edge("uses_font", &font.id, &target, asset.is_some(), data, font.location.as_ref())?;
            }
        }
        for element in &self.elements {
            let location = element.location.as_ref();
            if let Some(name) = named_attribute(element, ["spriteType", "quadTextureSprite"]) {
                let sprite = sprites_by_name.get(&name.to_lowercase());
                let data = metadata([("spriteName", json!(name))]);
                graph.edge("uses_sprite", &element.id, &resolve(sprite, "sprite", name), sprite.is_some(), data, location)?;
            }
            if let Some(name) = named_attribute(element, ["font", "buttonFont"]) {
                let font = fonts_by_name.get(&name.to_lowercase());
                let target = font.map_or_else(|| format!("font:{name}"), |font| font.id.clone());
                let data = metadata([("fontName", json!(name))]);
                graph.edge("uses_font", &element.id, &target, font.is_some(), data, location)?;
            }
            for key in LOCALISATION_ATTRIBUTES {
                let Some(value) = localisation_attribute(&element.attributes, key) else { continue };
                if !is_static_reference(value) {
                    continue;
                }
                let entry = localisation_by_key.get(value);
                // A text that matches no key and is not in key form is drawn as written.
                if entry.is_none() && !gui_text_looks_like_localisation_key(value) {
                    continue;
                }
                let target = entry.cloned().unwrap_or_else(|| format!("localisation:{value}"));
                let data = metadata([("field", json!(key)), ("key", json!(value))]);
                graph.edge("uses_localisation", &element.id, &target, entry.is_some(), data, location)?;
            }
        }
        for gui in &self.scripted_guis {
            let location = gui.location.as_ref();
            for image in gui.image_definitions.iter().flatten() {
                for choice in &image.choices {
                    let sprite = sprites_by_name.get(&choice.sprite_name.to_lowercase());
                    let data = metadata([("elementName", json!(image.element_name)), ("spriteName", json!(choice.sprite_name))]);
                    let target = resolve(sprite, "sprite", &choice.sprite_name);
                    graph.edge("uses_sprite", &gui.id, &target, sprite.is_some(), data, choice.location.as_ref())?;
                }
            }
            if let Some(name) = &gui.window_name {
                let window = elements_by_name.get(name.as_str());
                let data = metadata([("windowName", json!(name))]);
                graph.edge("window", &gui.id, &resolve(window, "gui_element", name), window.is_some(), data, location)?;
            }
            if let Some(name) = gui.parent_window_name.as_ref().or(gui.parent_window_token.as_ref()) {
                let parent = elements_by_name.get(name.as_str());
                let parent_id = parent.map_or_else(|| deterministic_id("parent_window", &json!(name)), |id| id.to_string());
                if parent.is_none() && !graph.node_ids.contains(&parent_id) {
                    graph.node(parent_id.clone(), "parent_window", name, &gui.source_path, None, BTreeMap::new())?;
                }
                let data = metadata([("token", json!(parent.is_none()))]);
                graph.edge("parent_window", &gui.id, &parent_id, true, data, location)?;
            }
            if let Some(name) = &gui.parent_scripted_gui {
                let parent = scripted_by_name.get(name.as_str());
                let target = resolve(parent, "scripted_gui", name);
                graph.edge("parent_scripted_gui", &gui.id, &target, parent.is_some(), BTreeMap::new(), location)?;
            }
            for (actions, prefix, field, kind) in
                [(&gui.effects, "gui_effect", "effect", "button_effect"), (&gui.triggers, "gui_trigger", "trigger", "button_trigger")]
            {
                for action in actions {
                    let element_name = action_element_name(action);
                    let element = elements_by_name.get(element_name);
                    let mut key = Map::new();
                    key.insert("id".into(), json!(gui.id));
                    key.insert(field.into(), json!(action));
                    let from = deterministic_id(prefix, &Value::Object(key));
                    let data = metadata([("action", json!(action))]);
                    graph.edge(kind, &from, &resolve(element, "gui_element", element_name), element.is_some(), data, location)?;
                }
            }
            for property in &gui.properties {
                let element = elements_by_name.get(property.as_str());
                let data = metadata([("property", json!(property))]);
                graph.edge("property_target", &gui.id, &resolve(element, "gui_element", property), element.is_some(), data, location)?;
            }
            for list in &gui.dynamic_list_definitions {
                for (scope, container) in [("generic", &list.entry_container), ("country", &list.country_scope_entry_container)] {
                    let Some(container) = container else { continue };
                    let element = elements_by_name.get(container.as_str());
                    let data = metadata([("dynamicList", json!(list.name)), ("scope", json!(scope)), ("containerName", json!(container))]);
                    let target = resolve(element, "gui_element", container);
                    graph.edge("dynamic_list_template", &gui.id, &target, element.is_some(), data, list.location.as_ref())?;
                }
            }
        }
        for pending in &self.pending_decisions {
            let target = scripted_by_name.get(pending.target.as_str());
            let data = metadata([("scriptedGui", json!(pending.target))]);
            graph.edge(
                "decision_category_entry",
                &pending.from,
                &resolve(target, "scripted_gui", &pending.target),
                target.is_some(),
                data,
                Some(&pending.location),
            )?;
        }
        Ok(())
    }
}

fn skipped_inventory_could_resolve(kind: &str, coverage: &Coverage) -> bool {
    match kind {
        // GFX definition files can contain both sprite and font definitions.
        "uses_sprite" | "static_fallback" | "uses_font" => coverage.has_kind(SymbolKind::Sprite),
        "uses_localisation" => coverage.has_kind(SymbolKind::Localisation),
        "window" | "button_effect" | "button_trigger" | "property_target" | "dynamic_list_template" => coverage.has_kind(SymbolKind::GuiElement),
        "parent_scripted_gui" | "decision_category_entry" => coverage.has_kind(SymbolKind::ScriptedGui),
        _ => false,
    }
}

fn reference_label(edge: &GuiSourceEdge) -> String {
    let value = ["texturePath", "spriteName", "fontName", "key"].iter().find_map(|key| edge.metadata.get(*key).filter(|value| !value.is_null()));
    match value {
        None => edge.to.clone(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => canonical_json(other),
    }
}

fn reference_diagnostic(edge: &GuiSourceEdge) -> Option<Diagnostic> {
    if edge.resolved
        || matches!(edge.kind.as_str(), "uses_texture" | "animation_sheet" | "animation_source_frame")
        || (edge.kind == "uses_font" && edge.metadata.contains_key("assetPath"))
    {
        return None;
    }
    if edge.location.as_ref().is_some_and(|location| !location.path.starts_with("mod:") && !location.path.starts_with("fixture:")) {
        return None;
    }
    let partial = edge.partial_inventory == Some(true);
    let words = edge.kind.replace('_', " ");
    let label = reference_label(edge);
    let mut diagnostic = Diagnostic::new(
        if partial { "GUI_REFERENCE_UNRESOLVED_PARTIAL" } else { "GUI_REFERENCE_UNRESOLVED" },
        if partial { Severity::Warning } else { Severity::Error },
        Category::Reference,
        if partial {
            format!("The partial GUI inventory cannot resolve {words} reference {label}; a skipped source could define it")
        } else {
            format!("Unresolved GUI {words} reference: {label}")
        },
    );
    diagnostic.location = edge.location.clone();
    let mut details = Map::from_iter([
        ("edgeId".to_string(), json!(edge.id)),
        ("edgeKind".to_string(), json!(edge.kind)),
        ("from".to_string(), json!(edge.from)),
        ("to".to_string(), json!(edge.to)),
    ]);
    if partial {
        details.insert("partialInventory".into(), json!(true));
    }
    diagnostic.details = Some(details);
    Some(diagnostic)
}

/// `localisation/replace/**` or `localisation/<language>/replace/**`.
fn in_replace_folder(relative_path: &str) -> bool {
    let lower = relative_path.replace('\\', "/").to_lowercase();
    let segments: Vec<&str> = lower.split('/').collect();
    segments.first() == Some(&"localisation")
        && ((segments.get(1) == Some(&"replace") && segments.len() > 2) || (segments.get(2) == Some(&"replace") && segments.len() > 3))
}

static DEPENDENCY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$([A-Za-z0-9_.-]+)(?:\|[^$]*)?\$").expect("a fixed pattern"));

enum Parsed<'t> {
    Script(Document<'t>),
    Localisation(Localisation),
    Other,
}

/// `buildGuiSourceGraph`. `maximum_localisation_candidates` is the test limit of the TypeScript
/// function; `None` is the node ceiling.
pub fn build_gui_source_graph(
    files: &[SourceFile],
    additional_localisation_keys: &[String],
    maximum_localisation_candidates: Option<usize>,
) -> Result<GuiSourceGraph, GuiError> {
    let active: Vec<&SourceFile> = files.iter().filter(|file| !file.shadowed).collect();
    let font_sets = font_file_group_sets(&active);
    let mut sorted = active.clone();
    sorted.sort_by(|a, b| compare_code_units(&a.display_path, &b.display_path));
    let kinds: Vec<Option<&'static str>> = sorted.par_iter().map(|file| file_kind(file)).collect();
    let needs_parse = |index: usize| {
        let lower = normalize_asset_path(&sorted[index].relative_path);
        match kinds[index] {
            Some("animation_source_manifest") => false,
            Some(_) => true,
            None => lower.ends_with(".txt") || lower.ends_with(".gui") || lower.ends_with(".gfx"),
        }
    };
    let decoded: Vec<Option<(Cow<'_, str>, bool)>> =
        (0..sorted.len()).into_par_iter().map(|index| needs_parse(index).then(|| decode(&sorted[index].bytes))).collect();
    let mut parsed: Vec<Parsed<'_>> = (0..sorted.len())
        .into_par_iter()
        .map(|index| {
            let Some((text, lossy)) = &decoded[index] else { return Parsed::Other };
            let bytes = &sorted[index].bytes;
            if kinds[index] == Some("localisation_file") {
                Parsed::Localisation(parse_localisation_detailed(text, bytes.len(), bytes.starts_with(&[0xEF, 0xBB, 0xBF])))
            } else {
                let loss = if *lossy { windows_1252_loss(bytes) } else { None };
                Parsed::Script(parse_clausewitz_detailed(text, bytes.len(), loss.as_ref()))
            }
        })
        .collect();

    let mut builder = Builder::default();
    let mut coverage = Coverage::new();
    let mut diagnostics = Collector::default();
    let mut source_hashes = BTreeMap::new();
    let mut texture_nodes: HashMap<String, String> = HashMap::new();
    let mut font_asset_nodes: HashMap<String, String> = HashMap::new();
    let mut frame_nodes: HashMap<String, String> = HashMap::new();
    let mut localisation_files: Vec<(usize, String)> = Vec::new();

    for (index, file) in sorted.iter().copied().enumerate() {
        source_hashes.insert(file.display_path.clone(), file.sha256.clone());
        if coverage.skipped_paths.contains(&file.display_path) {
            continue;
        }
        let kind = kinds[index];
        let path = file.display_path.as_str();
        let owned = matches!(file.root_kind, RootKind::Mod | RootKind::Fixture);
        let file_node = match kind {
            Some(kind) => {
                let id = deterministic_id("gui_file", &json!({ "kind": kind, "path": path }));
                let data = metadata([("rootKind", json!(file.root_kind.as_str())), ("loadOrder", json!(file.load_order)), ("sha256", json!(file.sha256))]);
                builder.graph.node(id.clone(), kind, basename(&file.relative_path), path, None, data)?;
                Some(id)
            }
            None => None,
        };
        let normalized = normalize_asset_path(&file.relative_path);
        if normalized.starts_with("hoi4_agent/animation_sources/") && !normalized.ends_with(".json") {
            let id = deterministic_id("gui_animation_source_frame", &json!({ "path": path }));
            frame_nodes.insert(normalized.clone(), id.clone());
            let data = metadata([("relativePath", json!(file.relative_path)), ("sha256", json!(file.sha256))]);
            builder.graph.node(id, "animation_source_frame", basename(&normalized), path, None, data)?;
        }
        let suffix = extension(&normalized);
        if matches!(suffix, ".png" | ".tga" | ".bmp" | ".dds") {
            let id = deterministic_id("gui_texture", &json!({ "path": path }));
            texture_nodes.insert(normalized.clone(), id.clone());
            let data = metadata([("relativePath", json!(file.relative_path)), ("format", json!(&suffix[1..]))]);
            builder.graph.node(id, "texture", basename(&normalized), path, None, data)?;
        }
        if matches!(suffix, ".ttf" | ".otf" | ".ttc" | ".woff" | ".woff2" | ".fnt") {
            let id = deterministic_id("gui_font_asset", &json!({ "path": path }));
            font_asset_nodes.insert(normalized.clone(), id.clone());
            let data = metadata([("asset", json!(true)), ("relativePath", json!(file.relative_path))]);
            builder.graph.node(id.clone(), "font", basename(&normalized), path, None, data)?;
            if suffix == ".fnt" {
                let name = basename(&normalized);
                let font = GuiFontDefinition {
                    id,
                    name: name.strip_suffix(".fnt").filter(|stem| !stem.is_empty()).unwrap_or(name).to_string(),
                    source_path: path.to_string(),
                    location: None,
                    kind: "bmfont".to_string(),
                    is_override: false,
                    languages: Vec::new(),
                    asset_paths: vec![file.relative_path.clone()],
                    size: None,
                    colour: None,
                    border_colour: None,
                    text_colours: None,
                    raw_source: None,
                    font_files: None,
                    font_file_groups: None,
                    line_height: None,
                    baseline: None,
                    antialias: None,
                    language_overrides: None,
                };
                add_domain_entry(&mut builder.fonts, font, "font", GUI_GRAPH_MAX_NODES)?;
            }
        }
        if let Some(node) = &file_node {
            if kind == Some("localisation_file") {
                localisation_files.push((index, node.clone()));
                continue;
            }
            if kind == Some("animation_source_manifest") {
                builder.index_animation_manifest(file, node, &mut diagnostics)?;
                continue;
            }
        }
        let (Some((source, _)), Parsed::Script(document)) = (&decoded[index], std::mem::replace(&mut parsed[index], Parsed::Other)) else {
            continue;
        };
        let text = Text::new(path, source);
        if !coverage.record(file, &text, document.diagnostics.retained(), &document.diagnostics.retained_limits()) {
            continue;
        }
        if owned {
            for diagnostic in document.diagnostics.retained().iter().filter_map(|diagnostic| text.diagnostic(diagnostic)) {
                diagnostics.push(diagnostic);
            }
        }
        let root = &document.root;
        let Some(node) = file_node else {
            if normalized.starts_with("common/decisions/") || normalized.starts_with("common/decision_categories/") {
                builder.index_decision_entries(root, file, &text, None)?;
            }
            continue;
        };
        match kind {
            Some("gui_file") => builder.index_elements(root, &text, &node)?,
            Some("gfx_file") => builder.index_sprites_and_fonts(root, &text, &node, &font_sets)?,
            Some("scripted_gui_file") => {
                if normalized.starts_with("common/focus_inlay_windows/") {
                    builder.index_focus_inlays(root, &text, &node)?;
                } else {
                    builder.index_scripted_guis(root, &text, &node)?;
                }
            }
            Some("scripted_localisation_file") => builder.index_scripted_localisation(root, &text, &node)?,
            _ => {}
        }
        if !file.relative_path.to_lowercase().contains("common/scripted_guis/") {
            builder.index_decision_entries(root, file, &text, None)?;
        }
    }

    let maximum = GUI_GRAPH_MAX_NODES.min(maximum_localisation_candidates.unwrap_or(GUI_GRAPH_MAX_NODES));
    if maximum < 1 {
        return Err(GuiError::new("GUI_LOCALISATION_BUDGET_INVALID", "Localisation candidate limit must be a positive safe integer"));
    }
    let mut keys = builder.referenced_localisation_keys();
    keys.extend(additional_localisation_keys.iter().cloned());
    let mut referenced: HashSet<String> = HashSet::new();
    keys.retain(|key| referenced.insert(key.clone()));
    // Positions are computed only for the entries the graph keeps.
    let mut candidates: HashMap<String, Vec<(usize, LocalisationEntry)>> = HashMap::new();
    let mut localisation_texts: HashMap<usize, (Text<'_>, String)> = HashMap::new();
    let mut candidate_count = 0usize;
    // The first candidate of a key is the one the game shows: higher load order first, and within
    // one root a file in a `replace` folder before the root's other files.
    localisation_files.sort_by(|(left, _), (right, _)| {
        let (left, right) = (sorted[*left], sorted[*right]);
        right
            .load_order
            .cmp(&left.load_order)
            .then_with(|| in_replace_folder(&right.relative_path).cmp(&in_replace_folder(&left.relative_path)))
            .then_with(|| compare_code_units(&left.display_path, &right.display_path))
    });
    for (index, node) in localisation_files {
        let file = sorted[index];
        let (Some((source, _)), Parsed::Localisation(document)) = (&decoded[index], std::mem::replace(&mut parsed[index], Parsed::Other)) else {
            continue;
        };
        let text = Text::new(&file.display_path, source);
        if !coverage.record(file, &text, document.diagnostics.retained(), &document.diagnostics.retained_limits()) {
            continue;
        }
        if matches!(file.root_kind, RootKind::Mod | RootKind::Fixture) {
            for diagnostic in document.diagnostics.retained().iter().filter_map(|diagnostic| text.diagnostic(diagnostic)) {
                diagnostics.push(diagnostic);
            }
        }
        for entry in document.entries {
            candidate_count += 1;
            if candidate_count > maximum {
                return Err(budget(
                    "GUI_LOCALISATION_BUDGET_BLOCKED",
                    "Localisation dependency inventory exceeds the fixed candidate ceiling",
                    vec![("maximumCandidates", json!(maximum))],
                ));
            }
            candidates.entry(entry.key.clone()).or_default().push((index, entry));
        }
        localisation_texts.insert(index, (text, node));
    }
    let mut pending = 0;
    while pending < keys.len() {
        let key = keys[pending].clone();
        pending += 1;
        let Some(found) = candidates.get(&key) else { continue };
        for (index, entry) in found {
            let Some((text, file_node)) = localisation_texts.get(index) else { continue };
            let value = GuiLocalisationValue {
                key: entry.key.clone(),
                language: entry.language.clone(),
                value: entry.value.clone(),
                source_path: text.display.to_string(),
                location: Some(text.location(entry.start, entry.end, None)),
            };
            add_domain_entry(&mut builder.localisation, value.clone(), "localisation", GUI_GRAPH_MAX_NODES)?;
            let id = deterministic_id("gui_loc", &json!(value));
            let data = metadata([("language", json!(value.language)), ("value", json!(value.value))]);
            builder.graph.node(id.clone(), "localisation", &key, &value.source_path, value.location.clone(), data)?;
            builder.graph.contains(file_node, &id, value.location.as_ref())?;
            for dependency in DEPENDENCY.captures_iter(&value.value) {
                let dependency = dependency[1].to_string();
                if referenced.insert(dependency.clone()) {
                    keys.push(dependency);
                }
            }
        }
    }

    builder.link(&texture_nodes, &font_asset_nodes)?;
    builder.link_animation_sources(&texture_nodes, &frame_nodes)?;
    for diagnostic in &coverage.diagnostics {
        diagnostics.push(diagnostic.clone());
    }
    if !coverage.complete {
        let mut diagnostic = Diagnostic::new(
            "GUI_INVENTORY_PARTIAL",
            Severity::Warning,
            Category::Reference,
            if coverage.skipped_count == 0 {
                "The GUI inventory is incomplete because the shared index reached a fixed record limit".to_string()
            } else {
                let plural = if coverage.skipped_count == 1 { "" } else { "s" };
                format!("The GUI inventory skipped {} over-limit source{plural}", coverage.skipped_count)
            },
        );
        let sample: Vec<Value> =
            coverage.skipped_sources.iter().take(10).map(|source| json!({ "path": source["path"], "reasonCodes": source["reasonCodes"] })).collect();
        diagnostic.details = Some(Map::from_iter([
            ("skippedSourceCount".to_string(), json!(coverage.skipped_count)),
            ("retainedSkippedSources".to_string(), json!(coverage.skipped_sources.len())),
            ("skippedSources".to_string(), Value::Array(sample)),
        ]));
        diagnostics.push(diagnostic);
    }
    let mut graph = builder.graph;
    for edge in &mut graph.edges {
        if !edge.resolved && skipped_inventory_could_resolve(&edge.kind, &coverage) {
            edge.partial_inventory = Some(true);
        }
    }
    for diagnostic in graph.edges.iter().filter_map(reference_diagnostic) {
        diagnostics.push(diagnostic);
    }
    let mut nodes = graph.nodes;
    let mut edges = graph.edges;
    let mut elements = builder.elements;
    let mut sprites = builder.sprites;
    let mut fonts = builder.fonts;
    let mut scripted_guis = builder.scripted_guis;
    let mut animation_sources = builder.animation_sources;
    let mut scripted_localisation = builder.scripted_localisation;
    let mut localisation = builder.localisation;
    nodes.sort_by(|a, b| compare_code_units(&a.id, &b.id));
    edges.sort_by(|a, b| compare_code_units(&a.id, &b.id));
    elements.sort_by(|a, b| a.definition_order.cmp(&b.definition_order).then_with(|| compare_code_units(&a.id, &b.id)));
    sprites.sort_by(|a, b| compare_code_units(&a.name, &b.name).then_with(|| compare_code_units(&a.source_path, &b.source_path)));
    fonts.sort_by(|a, b| compare_code_units(&a.name, &b.name).then_with(|| compare_code_units(&a.source_path, &b.source_path)));
    scripted_guis.sort_by(|a, b| compare_code_units(&a.name, &b.name));
    let sprite_of = |manifest: &GuiAnimationSourceManifest| manifest.document.get("sprite").and_then(Value::as_str).unwrap_or_default().to_string();
    animation_sources.sort_by(|a, b| compare_code_units(&sprite_of(a), &sprite_of(b)).then_with(|| compare_code_units(&a.source_path, &b.source_path)));
    scripted_localisation.sort_by(|a, b| compare_code_units(&a.name, &b.name));
    localisation.sort_by(|a, b| compare_code_units(&a.language, &b.language).then_with(|| compare_code_units(&a.key, &b.key)));
    let mut files_scanned: Vec<String> = active.iter().map(|file| file.display_path.clone()).collect();
    files_scanned.sort_by(|a, b| compare_code_units(a, b));
    let mut diagnostics = diagnostics.values();
    sort_diagnostics(&mut diagnostics);
    let skipped_kinds: BTreeSet<&str> = coverage.skipped_kinds.iter().map(|kind| kind.as_str()).collect();
    Ok(GuiSourceGraph {
        complete: coverage.complete,
        skipped_source_count: coverage.skipped_count,
        skipped_sources: coverage.skipped_sources,
        skipped_possible_symbol_kinds: skipped_kinds.into_iter().map(str::to_string).collect(),
        nodes,
        edges,
        elements,
        sprites,
        fonts,
        text_colours: builder.text_colours,
        scripted_guis,
        animation_sources,
        scripted_localisation,
        localisation,
        source_hashes,
        files_scanned,
        diagnostics,
    })
}

/// One key written on a GUI element, or inside one of its nested blocks, as the game reads it
/// (`GuiElementKeyUse`).
#[derive(Clone, Debug, PartialEq)]
pub struct GuiElementKeyUse {
    /// The element type as written, for example `iconType`.
    pub element_type: String,
    pub element_name: String,
    /// The same location the element's definition records.
    pub element_location: SourceLocation,
    /// The keys of the nested blocks that hold this key, outermost first.
    pub parents: Vec<String>,
    pub key: String,
    pub location: SourceLocation,
    /// Whether the key's value is a block.
    pub block: bool,
    /// A bare word (no `= value`) inside a point block such as `size = { width height }`.
    pub bare_word: bool,
    /// The value as written without its quotes, when it is not a block.
    pub value: Option<String>,
    /// Whether that value is quoted.
    pub quoted: bool,
    /// Whether the element stands directly in `guiTypes`, not inside another element.
    pub top_level: bool,
}

/// Blocks whose entries are coordinates (`x`/`y` or `width`/`height`).
pub const GUI_POINT_BLOCK_KEYS: [&str; 7] = ["size", "position", "bordersize", "spacing", "margin", "slotsize", "tilesize"];

struct KeyElement {
    element_type: String,
    element_name: String,
    element_location: SourceLocation,
    top_level: bool,
}

impl KeyElement {
    fn key_use(&self, parents: &[String], key: &str, location: SourceLocation) -> GuiElementKeyUse {
        GuiElementKeyUse {
            element_type: self.element_type.clone(),
            element_name: self.element_name.clone(),
            element_location: self.element_location.clone(),
            parents: parents.to_vec(),
            key: key.to_string(),
            location,
            block: false,
            bare_word: false,
            value: None,
            quoted: false,
            top_level: self.top_level,
        }
    }
}

struct KeyWalk<'w, 't> {
    text: &'w Text<'t>,
    uses: Vec<GuiElementKeyUse>,
}

impl KeyWalk<'_, '_> {
    fn keys(&mut self, block: &Block<'_>, element: &KeyElement, parents: &mut Vec<String>) {
        let point_block = parents.last().is_some_and(|parent| GUI_POINT_BLOCK_KEYS.iter().any(|key| key.eq_ignore_ascii_case(parent)));
        for entry in &block.entries {
            match entry {
                Entry::Scalar(scalar) => {
                    let value = scalar.value.as_ref();
                    if point_block && !is_plain_number(value.strip_suffix('%').unwrap_or(value)) {
                        let location = self.text.location(scalar.start, scalar.end, None);
                        self.uses.push(GuiElementKeyUse { bare_word: true, ..element.key_use(parents, value, location) });
                    }
                }
                Entry::Block(_) => {}
                Entry::Assignment(assignment) => {
                    if is_gui_element(assignment, Some(&element.element_type)) {
                        self.element(assignment, Some(&element.element_type));
                        continue;
                    }
                    let key = assignment.key.value.as_ref();
                    if key.starts_with('@') {
                        continue;
                    }
                    let location = self.text.location(assignment.key.start, assignment.key.end, None);
                    let mut found = element.key_use(parents, key, location);
                    match &assignment.value {
                        Node::Block(_) => found.block = true,
                        Node::Scalar(scalar) => {
                            found.value = Some(scalar.value.to_string());
                            found.quoted = scalar.quoted;
                        }
                    }
                    self.uses.push(found);
                    if let Node::Block(child) = &assignment.value {
                        parents.push(key.to_string());
                        self.keys(child, element, parents);
                        parents.pop();
                    }
                }
            }
        }
    }

    fn element(&mut self, assignment: &Assignment<'_>, parent_type: Option<&str>) {
        let Some(block) = as_block(&assignment.value) else { return };
        let name = block.first_scalar("name").map(|scalar| scalar.value.to_string());
        let Some(name) = name.filter(|_| is_gui_element(assignment, parent_type)) else {
            for child in block.assignments() {
                self.element(child, parent_type);
            }
            return;
        };
        let element = KeyElement {
            element_type: assignment.key.value.to_string(),
            element_location: self.text.assignment_location(assignment, &name),
            element_name: name,
            top_level: parent_type.is_none(),
        };
        self.keys(block, &element, &mut Vec::new());
    }
}

/// `guiElementKeyUses`: every key written on each GUI element of a file, in source order. Nested
/// elements are walked as elements of their own.
pub fn gui_element_key_uses(display_path: &str, bytes: &[u8]) -> Vec<GuiElementKeyUse> {
    let (source, lossy) = decode(bytes);
    let loss = if lossy { windows_1252_loss(bytes) } else { None };
    let document = parse_clausewitz_detailed(&source, bytes.len(), loss.as_ref());
    let text = Text::new(display_path, &source);
    let mut walk = KeyWalk { text: &text, uses: Vec::new() };
    for assignment in document.root.assignments() {
        walk.element(assignment, None);
    }
    walk.uses
}
