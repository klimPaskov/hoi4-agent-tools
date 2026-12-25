//! Fixed ceilings of the GUI tools.
//!
//! Adapted from `src/hoi4_agent_tools/gui/limits.ts` (main b55a8aad). Values are the TypeScript
//! ones.

pub const GUI_GRAPH_MAX_ELEMENTS: usize = 50_000;
pub const GUI_GRAPH_MAX_NODES: usize = 500_000;
pub const GUI_GRAPH_MAX_EDGES: usize = 1_000_000;
pub const GUI_VALIDATION_MAX_PAIR_COMPARISONS: usize = 2_000_000;
pub const GUI_VALIDATION_MAX_ANCESTOR_HOPS: usize = 2_000_000;
pub const GUI_VALIDATION_MAX_DIAGNOSTICS: usize = 2_000;
pub const GUI_SCENE_MAX_DEPTH: usize = 128;
pub const GUI_SCENE_MAX_ELEMENTS: usize = 10_000;
pub const GUI_SCENE_MAX_WORK: usize = 100_000;
pub const GUI_SCENARIO_MAX_LIST_KEYS: usize = 256;
pub const GUI_SCENARIO_MAX_ROWS: usize = 10_000;
pub const GUI_SCENARIO_MAX_KEYS: usize = 100_000;
pub const GUI_SCENARIO_MAX_STRING_CHARACTERS: usize = 1_000_000;
pub const GUI_TEXT_MAX_CHARACTERS: usize = 16_384;
pub const GUI_SCENE_MAX_TEXT_CHARACTERS: usize = 262_144;
pub const GUI_SCENE_MAX_TEXT_LAYOUT_OPERATIONS: usize = 32_768;
pub const GUI_TEXT_MAX_MISSING_GLYPH_SAMPLES: usize = 64;
pub const GUI_BMFONT_MAX_BYTES: usize = 2_097_152;
pub const GUI_BMFONT_MAX_RECORDS: usize = 50_000;
pub const GUI_BMFONT_MAX_FIELDS_PER_RECORD: usize = 32;
pub const GUI_BMFONT_MAX_PAGES: usize = 256;
pub const GUI_BMFONT_MAX_CHARACTERS: usize = 32_768;
pub const GUI_BMFONT_MAX_KERNING_PAIRS: usize = 32_768;
// The game's own CJK font files (1.20.3) are up to about 17 MB.
pub const GUI_BINARY_FONT_MAX_BYTES: usize = 33_554_432;
pub const GUI_TEXT_PACKAGE_MAX_FILES: usize = 32;
pub const GUI_TEXT_PACKAGE_MAX_BYTES: usize = 16_777_216;
