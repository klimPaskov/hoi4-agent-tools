//! Which keys the game's GUI loader parses on each element type and inside each of its nested
//! blocks, and the values it refuses.
//!
//! Adapted from `src/hoi4_agent_tools/gui/engine-keys.ts` (main 2be6b32). The allowed keys are
//! the ones the installed game's own `.gui` files write at the same place. `ACCEPTED_UNUSED_KEYS`
//! is empty in TypeScript and therefore not ported.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation};
use hoi4_engine::symbol_index::RootKind;
use serde_json::{Map, Value, json};

use crate::source_graph::{GUI_POINT_BLOCK_KEYS, GuiElementKeyUse, SourceFile, gui_element_key_uses};
use crate::types::GuiElementDefinition;

/// The keys the game's files write at each place.
#[derive(Debug)]
pub struct GuiEngineKeyInventory {
    /// Content revision of the game `.gui` files the inventory was read from.
    pub revision: String,
    pub file_count: usize,
    /// [`place_key`] to the lower-case keys written there.
    pub keys: HashMap<String, HashSet<String>>,
    /// The subset the game's files write as a block.
    pub block_keys: HashMap<String, HashSet<String>>,
}

/// The element types that declare a scrollbar, by lower-case name.
pub type ScrollbarTypes = HashMap<String, BTreeSet<String>>;

const INVENTORY_CACHE_ENTRIES: usize = 2;
static INVENTORIES: Mutex<Vec<Arc<GuiEngineKeyInventory>>> = Mutex::new(Vec::new());

const SCROLLBAR_FILES_MAX: usize = 4096;
type Scrollbars = Arc<Vec<(String, String)>>;
/// The scrollbars each file declares, by its content: most files stay the same between calls.
static SCROLLBARS_BY_CONTENT: LazyLock<Mutex<HashMap<String, Scrollbars>>> = LazyLock::new(Mutex::default);

/// `icontype` for a key on an iconType, `scrollbartype/slider` inside its slider block.
pub fn place_key(element_type: &str, parents: &[String]) -> String {
    let mut key = element_type.to_lowercase();
    for parent in parents {
        key.push('/');
        key.push_str(&parent.to_lowercase());
    }
    key
}

fn is_gui_file(file: &SourceFile) -> bool {
    !file.shadowed && file.relative_path.to_lowercase().ends_with(".gui")
}

fn is_game_file(file: &SourceFile) -> bool {
    matches!(file.root_kind, RootKind::Game | RootKind::Dlc)
}

/// The inventory of the game's own `.gui` files, cached by their content.
pub fn gui_engine_key_inventory(game_files: &[SourceFile]) -> Option<Arc<GuiEngineKeyInventory>> {
    let mut files: Vec<&SourceFile> = game_files.iter().filter(|file| is_game_file(file) && is_gui_file(file)).collect();
    if files.is_empty() {
        return None;
    }
    files.sort_by(|left, right| compare_code_units(&left.display_path, &right.display_path));
    let revision = hash_canonical(&Value::Array(files.iter().map(|file| json!([file.display_path, file.sha256])).collect()));
    let mut cache = INVENTORIES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cached) = cache.iter().find(|inventory| inventory.revision == revision) {
        return Some(Arc::clone(cached));
    }
    let mut keys: HashMap<String, HashSet<String>> = HashMap::new();
    let mut block_keys: HashMap<String, HashSet<String>> = HashMap::new();
    for file in &files {
        for found in gui_element_key_uses(&file.display_path, &file.bytes) {
            if found.bare_word {
                continue;
            }
            let place = place_key(&found.element_type, &found.parents);
            let key = found.key.to_lowercase();
            if found.block {
                block_keys.entry(place.clone()).or_default().insert(key.clone());
            }
            keys.entry(place).or_default().insert(key);
        }
    }
    let inventory = Arc::new(GuiEngineKeyInventory { revision, file_count: files.len(), keys, block_keys });
    cache.push(Arc::clone(&inventory));
    if cache.len() > INVENTORY_CACHE_ENTRIES {
        cache.remove(0);
    }
    Some(inventory)
}

fn declared_scrollbars(file: &SourceFile) -> Scrollbars {
    let mut cache = SCROLLBARS_BY_CONTENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = cache.get(&file.sha256) {
        return Arc::clone(known);
    }
    let mut declared: BTreeSet<(String, String)> = BTreeSet::new();
    for found in gui_element_key_uses(&file.display_path, &file.bytes) {
        let element_type = found.element_type.to_lowercase();
        if element_type == "scrollbartype" || element_type == "extendedscrollbartype" {
            declared.insert((found.element_name.to_lowercase(), element_type));
        }
    }
    let scrollbars: Scrollbars = Arc::new(declared.into_iter().collect());
    if cache.len() >= SCROLLBAR_FILES_MAX {
        cache.clear();
    }
    cache.insert(file.sha256.clone(), Arc::clone(&scrollbars));
    scrollbars
}

/// The scrollbar declarations of every loaded file. A name declared as both kinds counts as both.
pub fn gui_scrollbar_types<'f>(files: impl IntoIterator<Item = &'f SourceFile>) -> ScrollbarTypes {
    let mut types = ScrollbarTypes::new();
    for file in files.into_iter().filter(|file| is_gui_file(file)) {
        for (name, element_type) in declared_scrollbars(file).iter() {
            types.entry(name.clone()).or_default().insert(element_type.clone());
        }
    }
    types
}

fn refusal(code: &str, message: String, location: &SourceLocation, details: Vec<(&str, Value)>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, Severity::Error, Category::Syntax, message);
    diagnostic.location = Some(location.clone());
    diagnostic.details = Some(details.into_iter().map(|(key, value)| (key.to_string(), value)).collect::<Map<String, Value>>());
    diagnostic
}

/// A value the game cannot use, although it reads the key: a text box scrollbar that crashes the
/// game, and quoted lower-case `orientation` and `format` values.
fn refused_value(found: &GuiElementKeyUse, scrollbars: Option<&ScrollbarTypes>) -> Option<(&'static str, String)> {
    let value = found.value.as_deref().filter(|value| !value.is_empty())?;
    if !found.parents.is_empty() {
        return None;
    }
    let key = found.key.to_lowercase();
    let element_type = found.element_type.to_lowercase();
    let location = format!("{} {}", found.element_type, found.element_name);
    let written = &found.key;
    if key == "scrollbartype"
        && element_type == "instanttextboxtype"
        && let Some(scrollbars) = scrollbars
    {
        let declared = scrollbars.get(&value.to_lowercase());
        if declared.is_some_and(|kinds| kinds.contains("scrollbartype")) {
            return None;
        }
        let why = if declared.is_none() { "no interface file declares" } else { "is an extendedScrollbarType" };
        return Some((
            "GUI_TEXT_SCROLLBAR_CRASHES_GAME",
            format!(
                "{location} has {written} = {value}, which {why}. The game crashes while it loads such a text box and writes nothing to error.log. Name a scrollbarType, such as the game's standardtext_slider."
            ),
        ));
    }
    let quoted_lower = found.quoted && value == value.to_lowercase() && value != value.to_uppercase();
    if !quoted_lower {
        return None;
    }
    if key == "orientation" && found.top_level && element_type == "containerwindowtype" {
        return Some((
            "GUI_VALUE_REFUSED_BY_ENGINE",
            format!(
                "{location} writes {written} = \"{value}\". On a top-level window the game refuses a quoted lower-case orientation (\"Not a valid orientation: {value}\" in error.log) and places the window without it. Write {written} = {value} without quotes."
            ),
        ));
    }
    if key == "format" && element_type == "instanttextboxtype" {
        return Some((
            "GUI_VALUE_REFUSED_BY_ENGINE",
            format!(
                "{location} writes {written} = \"{value}\". The game refuses a quoted lower-case format (\"Unknown format token {value}\" in error.log). Write {written} = {value} without quotes."
            ),
        ));
    }
    None
}

fn element_key(name: &str, location: &SourceLocation) -> String {
    format!("{}\u{0}{name}\u{0}{}:{}", location.path, location.start.line, location.start.column)
}

fn dotted(found: &GuiElementKeyUse) -> String {
    let mut path = found.parents.clone();
    path.push(found.key.clone());
    path.join(".")
}

/// `guiEngineKeyDiagnostics`: the refused keys and values of the given elements, in files outside
/// the installed game. The children of a refused key are not reported again.
pub fn gui_engine_key_diagnostics<'f>(
    files: impl IntoIterator<Item = &'f SourceFile>,
    elements: &[&GuiElementDefinition],
    inventory: Option<&GuiEngineKeyInventory>,
    scrollbars: Option<&ScrollbarTypes>,
) -> Vec<Diagnostic> {
    let Some(inventory) = inventory else { return Vec::new() };
    let selected: HashSet<String> =
        elements.iter().filter_map(|element| element.location.as_ref().map(|location| element_key(&element.name, location))).collect();
    let source_paths: HashSet<&str> = elements.iter().map(|element| element.source_path.as_str()).collect();
    let mut diagnostics = Vec::new();
    for file in files {
        if is_game_file(file) || !is_gui_file(file) || !source_paths.contains(file.display_path.as_str()) {
            continue;
        }
        let mut refused: HashSet<String> = HashSet::new();
        for found in gui_element_key_uses(&file.display_path, &file.bytes) {
            let element = element_key(&found.element_name, &found.element_location);
            if !selected.contains(&element) {
                continue;
            }
            if (0..found.parents.len()).any(|index| refused.contains(&format!("{element}\u{0}{}", found.parents[..=index].join(".")))) {
                continue;
            }
            let point_block = found.parents.last().is_some_and(|parent| GUI_POINT_BLOCK_KEYS.iter().any(|key| key.eq_ignore_ascii_case(parent)));
            let place = place_key(&found.element_type, &found.parents);
            let allowed = inventory.keys.get(&place);
            let key = found.key.to_lowercase();
            // A block where the game's files only ever write a value.
            let block_for_value =
                found.block && allowed.is_some_and(|keys| keys.contains(&key)) && !inventory.block_keys.get(&place).is_some_and(|keys| keys.contains(&key));
            let unread = found.bare_word || allowed.is_some_and(|keys| !keys.contains(&key)) || block_for_value;
            let written = dotted(&found);
            if !unread {
                if let Some((code, message)) = refused_value(&found, scrollbars) {
                    let details = vec![
                        ("elementType", json!(found.element_type)),
                        ("elementName", json!(found.element_name)),
                        ("key", json!(written)),
                        ("value", json!(found.value)),
                    ];
                    diagnostics.push(refusal(code, message, &found.location, details));
                }
                continue;
            }
            refused.insert(format!("{element}\u{0}{written}"));
            let mut details = vec![
                ("elementType", json!(found.element_type)),
                ("elementName", json!(found.element_name)),
                ("key", json!(written)),
                ("evidence", json!("installed-game-gui-files")),
                ("gameFileCount", json!(inventory.file_count)),
            ];
            let parents = found.parents.join(".");
            let element_type = &found.element_type;
            let name = &found.element_name;
            let written_key = &found.key;
            let location = if found.parents.is_empty() { format!("{element_type} {name}") } else { format!("{parents} of {element_type} {name}") };
            if block_for_value {
                details.push(("expectedValue", json!("scalar")));
                let message = format!(
                    "{location} writes {written_key} as a block, but every {element_type} in the installed game's interface files writes {written_key} = <value> there (for a scrollbarType, the name of a guiButtonType child). The game refuses the block's contents and loads the element without them."
                );
                diagnostics.push(refusal("GUI_KEY_REFUSED_BY_ENGINE", message, &found.location, details));
                continue;
            }
            if point_block {
                let mut expected: Vec<&str> = allowed.map(|keys| keys.iter().map(String::as_str).collect()).unwrap_or_default();
                expected.sort_by(|a, b| compare_code_units(a, b));
                let without = if found.bare_word { " without a value" } else { "" };
                let own = if expected.is_empty() { String::new() } else { format!("; the game's own files write {}", expected.join(" and ")) };
                if !expected.is_empty() {
                    details.push(("expectedKeys", json!(expected)));
                }
                let message = format!(
                    "{location} writes {written_key}{without}, which the game does not read there{own}. The game reports \"Malformed token: {written_key}\" and ignores it."
                );
                diagnostics.push(refusal("GUI_VALUE_MALFORMED", message, &found.location, details));
                continue;
            }
            let place_words = if found.parents.is_empty() { "on the element".to_string() } else { format!("in {parents}") };
            let message = format!(
                "{location} has {written_key}, which no {element_type} in the installed game's interface files writes {place_words}. The game refuses a key it does not parse there (\"Unexpected token: {written_key}\" in error.log) and loads the element without it."
            );
            diagnostics.push(refusal("GUI_KEY_REFUSED_BY_ENGINE", message, &found.location, details));
        }
    }
    diagnostics
}
