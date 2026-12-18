// Bounded headroom over the current installed-data qualification: 24,146 elements,
// 198,135 nodes, and 262,585 edges. Scene expansion remains independently capped below.
export const GUI_GRAPH_MAX_ELEMENTS = 50_000;
export const GUI_GRAPH_MAX_NODES = 500_000;
export const GUI_GRAPH_MAX_EDGES = 1_000_000;
export const GUI_VALIDATION_MAX_PAIR_COMPARISONS = 2_000_000;
export const GUI_VALIDATION_MAX_ANCESTOR_HOPS = 2_000_000;
export const GUI_VALIDATION_MAX_DIAGNOSTICS = 2_000;
export const GUI_SCENE_MAX_DEPTH = 128;
export const GUI_SCENE_MAX_ELEMENTS = 10_000;
export const GUI_SCENE_MAX_WORK = 100_000;
export const GUI_SCENARIO_MAX_LIST_KEYS = 256;
export const GUI_SCENARIO_MAX_ROWS = 10_000;
export const GUI_SCENARIO_MAX_KEYS = 100_000;
export const GUI_SCENARIO_MAX_STRING_CHARACTERS = 1_000_000;
export const GUI_TEXT_MAX_CHARACTERS = 16_384;
export const GUI_SCENE_MAX_TEXT_CHARACTERS = 262_144;
export const GUI_SCENE_MAX_TEXT_LAYOUT_OPERATIONS = 32_768;
export const GUI_TEXT_MAX_MISSING_GLYPH_SAMPLES = 64;
export const GUI_BMFONT_MAX_BYTES = 2_097_152;
export const GUI_BMFONT_MAX_RECORDS = 50_000;
export const GUI_BMFONT_MAX_FIELDS_PER_RECORD = 32;
export const GUI_BMFONT_MAX_PAGES = 256;
export const GUI_BMFONT_MAX_CHARACTERS = 32_768;
export const GUI_BMFONT_MAX_KERNING_PAIRS = 32_768;
// The game's own CJK font files (1.20.3) are up to about 17 MB.
export const GUI_BINARY_FONT_MAX_BYTES = 33_554_432;
export const GUI_TEXT_PACKAGE_MAX_FILES = 32;
export const GUI_TEXT_PACKAGE_MAX_BYTES = 16_777_216;
