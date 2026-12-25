//! The GUI data model: source graph, preview scenario, scene and render result.
//!
//! Adapted from `src/hoi4_agent_tools/gui/types.ts` (main b55a8aad). Field names are the
//! TypeScript ones (camelCase on the wire), absent optional fields are not written, and enum
//! values keep their TypeScript spelling, because the scene is hashed and shown to agents as
//! canonical JSON.

use std::collections::BTreeMap;

use hoi4_core::diagnostics::{Diagnostic, SourceLocation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A property value of a GUI element: string, number, boolean, list or object.
pub type GuiPropertyValue = Value;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiInsets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GuiRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuiPreviewState {
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "hover")]
    Hover,
    #[serde(rename = "selected")]
    Selected,
    #[serde(rename = "locked")]
    Locked,
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "warning")]
    Warning,
    #[serde(rename = "active")]
    Active,
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "empty-list")]
    EmptyList,
    #[serde(rename = "full-list")]
    FullList,
    #[serde(rename = "minimum-value")]
    MinimumValue,
    #[serde(rename = "maximum-value")]
    MaximumValue,
    #[serde(rename = "long-text")]
    LongText,
    #[serde(rename = "missing-localisation")]
    MissingLocalisation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriState {
    #[serde(rename = "true")]
    True,
    #[serde(rename = "false")]
    False,
    #[serde(rename = "unresolved")]
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiScenarioExpectations {
    pub visible: Vec<String>,
    pub hidden: Vec<String>,
    pub contained_by: BTreeMap<String, String>,
    pub centered_on: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTooltipDeclaration {
    pub target: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub padding: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiConditionResult {
    pub token: String,
    pub source_path: String,
    pub state: TriState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub localisation_key: Option<String>,
    pub unresolved: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuiBackground {
    #[serde(rename = "scene")]
    Scene,
    #[serde(rename = "transparent")]
    Transparent,
}

/// A preview scenario after `parsePreviewScenario`: every defaulted field is present.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiPreviewScenario {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<GuiTooltipDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub resolution: GuiSize,
    pub ui_scale: f64,
    pub state: GuiPreviewState,
    pub language: String,
    pub animation_time_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_time_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_values: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_results: Option<Vec<GuiConditionResult>>,
    pub variables: BTreeMap<String, f64>,
    pub flags: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_flags: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<GuiBackground>,
    pub lists: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    pub localisation: BTreeMap<String, String>,
    pub values: BTreeMap<String, Value>,
    pub scripted_gui: BTreeMap<String, Value>,
    pub visibility: BTreeMap<String, bool>,
    pub element_states: BTreeMap<String, GuiPreviewState>,
    pub selected_frames: BTreeMap<String, f64>,
    pub scroll_offsets: BTreeMap<String, f64>,
    pub gui_costs: BTreeMap<String, f64>,
    pub script_costs: BTreeMap<String, f64>,
    pub expectations: GuiScenarioExpectations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuiVisibilityReason {
    #[serde(rename = "visible")]
    Visible,
    #[serde(rename = "parent_hidden")]
    ParentHidden,
    #[serde(rename = "visibility_false")]
    VisibilityFalse,
    #[serde(rename = "outside_clip")]
    OutsideClip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuiVisibilityStatus {
    Shown,
    Hidden,
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuiEnablement {
    Enabled,
    Disabled,
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuiDisabledReason {
    #[serde(rename = "hidden")]
    Hidden,
    #[serde(rename = "click_through")]
    ClickThrough,
    #[serde(rename = "scenario_state")]
    ScenarioState,
    #[serde(rename = "scripted_enabled_false")]
    ScriptedEnabledFalse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HorizontalAlignment {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerticalAlignment {
    Top,
    Center,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetricSource {
    #[serde(rename = "fontkit")]
    Fontkit,
    #[serde(rename = "bmfont")]
    Bmfont,
    #[serde(rename = "approximation")]
    Approximation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTextureFrame {
    pub sprite_name: String,
    pub texture_path: String,
    pub frame: u32,
    pub frame_count: u32,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_uri: Option<String>,
    pub format: String,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTextInlineIcon {
    pub token: String,
    pub sprite_name: String,
    pub line_index: usize,
    pub offset_x: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite: Option<GuiTextureFrame>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTextColourRun {
    pub text: String,
    pub colour: String,
    pub offset_x: f64,
    pub width: f64,
}

/// One glyph of a text line: an outline path or a bitmap from a font atlas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GuiTextGlyph {
    #[serde(rename = "outline")]
    Outline { key: String, path: String, x: f64, y: f64, scale: f64 },
    #[serde(rename = "bitmap", rename_all = "camelCase")]
    Bitmap {
        key: String,
        data_uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_data_uri: Option<String>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlyphLineSource {
    #[serde(rename = "fontkit-path")]
    FontkitPath,
    #[serde(rename = "bmfont-atlas")]
    BmfontAtlas,
    #[serde(rename = "deterministic-fallback")]
    DeterministicFallback,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTextGlyphLine {
    pub source: GlyphLineSource,
    pub source_hash: String,
    pub width: f64,
    pub baseline: f64,
    pub baseline_modelled: bool,
    pub glyphs: Vec<GuiTextGlyph>,
    pub missing_glyphs: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTextLayout {
    pub text: String,
    pub lines: Vec<String>,
    pub line_widths: Vec<f64>,
    pub line_height: f64,
    pub font_size: f64,
    pub measured_width: f64,
    pub measured_height: f64,
    pub metric_source: MetricSource,
    pub horizontal_alignment: HorizontalAlignment,
    pub vertical_alignment: VerticalAlignment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_colour: Option<String>,
    pub glyph_lines: Vec<GuiTextGlyphLine>,
    pub overflow_x: bool,
    pub overflow_y: bool,
    pub fixed_size: bool,
    pub unresolved_tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour_runs: Option<Vec<Vec<GuiTextColourRun>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_icons: Option<Vec<GuiTextInlineIcon>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuiSpriteRenderMode {
    #[serde(rename = "stretch")]
    Stretch,
    #[serde(rename = "cornered-tile")]
    CorneredTile,
    #[serde(rename = "progressbar")]
    Progressbar,
    #[serde(rename = "masked-shield")]
    MaskedShield,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextureFilter {
    Linear,
    Nearest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureFiltering {
    pub magnification: TextureFilter,
    pub minification: TextureFilter,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSpriteShader {
    pub source_path: String,
    pub source_hash: String,
    pub effect: String,
    pub entry_point: String,
    pub texture_filtering: TextureFiltering,
    /// Four row-major affine RGBA rows, each with a fifth constant coefficient.
    pub colour_matrix: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiProgressShader {
    pub source_path: String,
    pub source_hash: String,
    pub effect: String,
    pub entry_point: String,
    pub composition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_filtering: Option<TextureFiltering>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiProgressColours {
    pub first: String,
    pub second: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiScroll {
    pub viewport: GuiRect,
    pub content_width: f64,
    pub content_height: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub maximum_x: f64,
    pub maximum_y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSceneElement {
    pub id: String,
    pub source_id: String,
    pub name: String,
    pub element_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub depth: i64,
    pub z_index: i64,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_reason: Option<GuiVisibilityReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_status: Option<GuiVisibilityStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_status_reason: Option<String>,
    pub clickable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enablement: Option<GuiEnablement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enablement_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<GuiDisabledReason>,
    pub click_through: bool,
    pub rect: GuiRect,
    pub unclipped_rect: GuiRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_rect: Option<GuiRect>,
    pub clipped: bool,
    pub scale: f64,
    pub state: GuiPreviewState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll: Option<GuiScroll>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite: Option<GuiTextureFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_sprite: Option<GuiTextureFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite_render_mode: Option<GuiSpriteRenderMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite_shader: Option<GuiSpriteShader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_shader: Option<GuiProgressShader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_colours: Option<GuiProgressColours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite_border_size: Option<GuiSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite_tiling_center: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_horizontal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<GuiTextLayout>,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub unsupported_attributes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_index: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FidelityItem {
    pub field: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// What the offline render models, approximates, ignores or cannot resolve, by category.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FidelityReport {
    pub modelled: Vec<FidelityItem>,
    pub approximated: Vec<FidelityItem>,
    pub ignored: Vec<FidelityItem>,
    pub missing: Vec<FidelityItem>,
    pub unsupported: Vec<FidelityItem>,
    pub unresolved: Vec<FidelityItem>,
}

impl FidelityReport {
    /// The category names and counts, in the order of `fidelityCategories`.
    pub fn counts(&self) -> [(&'static str, usize); 6] {
        [
            ("modelled", self.modelled.len()),
            ("approximated", self.approximated.len()),
            ("ignored", self.ignored.len()),
            ("missing", self.missing.len()),
            ("unsupported", self.unsupported.len()),
            ("unresolved", self.unresolved.len()),
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiTooltipPreview {
    pub target_id: String,
    pub localisation_key: String,
    pub placement: String,
    /// Background rectangle and sprite, sized from the measured text plus caller padding.
    pub element: GuiSceneElement,
    /// Text in the background's caller-declared inset, using the existing text layout.
    pub text_element: GuiSceneElement,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiScene {
    pub window_name: String,
    pub scenario: GuiPreviewScenario,
    pub resolution: GuiSize,
    pub elements: Vec<GuiSceneElement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_preview: Option<GuiTooltipPreview>,
    pub bounds: GuiRect,
    pub fidelity: FidelityReport,
    pub diagnostics: Vec<Diagnostic>,
    pub source_revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuiRenderVariant {
    #[serde(rename = "full")]
    Full,
    #[serde(rename = "cropped")]
    Cropped,
    #[serde(rename = "annotated")]
    Annotated,
    #[serde(rename = "click-regions")]
    ClickRegions,
    #[serde(rename = "source-map")]
    SourceMap,
}

impl GuiRenderVariant {
    pub fn as_str(self) -> &'static str {
        match self {
            GuiRenderVariant::Full => "full",
            GuiRenderVariant::Cropped => "cropped",
            GuiRenderVariant::Annotated => "annotated",
            GuiRenderVariant::ClickRegions => "click-regions",
            GuiRenderVariant::SourceMap => "source-map",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuiRenderedImage {
    pub variant: GuiRenderVariant,
    pub svg: String,
    pub png: Vec<u8>,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuiRenderResult {
    pub scene: GuiScene,
    pub images: Vec<GuiRenderedImage>,
    pub hierarchy_svg: String,
    pub layout_json: String,
    pub scenario_json: String,
    pub diagnostics: Vec<Diagnostic>,
    pub fidelity: FidelityReport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuiComparisonResult {
    pub width: i64,
    pub height: i64,
    pub changed_pixels: u64,
    pub changed_ratio: f64,
    pub png: Vec<u8>,
    pub json: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiCheck {
    pub id: String,
    pub passed: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiValidationResult {
    pub diagnostics: Vec<Diagnostic>,
    pub checks: Vec<GuiCheck>,
}

pub const FIDELITY_CATEGORIES: [&str; 6] = ["modelled", "approximated", "ignored", "missing", "unsupported", "unresolved"];

pub fn empty_fidelity_report() -> FidelityReport {
    FidelityReport::default()
}

// ---------------------------------------------------------------------------------------------
// The source graph (`GuiSourceGraph` and the definitions it holds).
// ---------------------------------------------------------------------------------------------

/// `GuiSourceNode`. `kind` is one of the `GuiSourceKind` strings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiSourceNode {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub metadata: BTreeMap<String, GuiPropertyValue>,
}

/// `GuiSourceEdge`. `kind` is one of the `GuiEdgeKind` strings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSourceEdge {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_inventory: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub metadata: BTreeMap<String, GuiPropertyValue>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSpriteDefinition {
    pub id: String,
    pub name: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub sprite_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_path2: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_colour: Option<String>,
    pub frame_count: u32,
    pub frame_animated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animation_rate_fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looping: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_on_show: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_on_loop: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader_features: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_size: Option<GuiSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_size: Option<GuiSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiling_center: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizontal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<f64>,
    pub raw_source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiFontDefinition {
    pub id: String,
    pub name: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub kind: String,
    #[serde(rename = "override")]
    pub is_override: bool,
    pub languages: Vec<String>,
    pub asset_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_colours: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_source: Option<String>,
    /// `truetypefont`: the name of the `fontfiles` set of `gfx/fonts/*.font` it draws with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_files: Option<String>,
    /// `truetypefont`: the groups of that set, each with its languages and files in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_file_groups: Option<Vec<GuiFontFileGroup>>,
    /// `truetypefont`: declared line height and baseline (from the line's top), in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<f64>,
    /// `antialias = no` draws hard-edged glyphs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antialias: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_overrides: Option<Vec<GuiFontLanguageOverride>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiFontFileGroup {
    pub languages: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiFontLanguageOverride {
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antialias: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_colour: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiElementDefinition {
    pub id: String,
    /// Source owner for renderer-instantiated native background and control parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_owner_id: Option<String>,
    pub name: String,
    pub element_type: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub child_ids: Vec<String>,
    pub attributes: BTreeMap<String, GuiPropertyValue>,
    pub unsupported_attributes: Vec<String>,
    pub raw_source: String,
    pub definition_order: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiPropertyDefinition {
    pub element_name: String,
    pub attributes: BTreeMap<String, GuiPropertyValue>,
    pub raw_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiDynamicListDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_container: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_scope_entry_container: Option<String>,
    pub raw_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiEffectDefinition {
    pub name: String,
    pub element_name: String,
    pub costs: BTreeMap<String, f64>,
    pub raw_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiTriggerDefinition {
    pub name: String,
    pub element_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constant_result: Option<bool>,
    pub raw_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiImageChoice {
    pub sprite_name: String,
    pub condition_expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiImageDefinition {
    pub element_name: String,
    pub choices: Vec<ScriptedGuiImageChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedGuiDefinition {
    pub id: String,
    pub name: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_window_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_window_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_scripted_gui: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_expression: Option<String>,
    pub effects: Vec<String>,
    pub effect_definitions: Vec<ScriptedGuiEffectDefinition>,
    pub triggers: Vec<String>,
    pub trigger_definitions: Vec<ScriptedGuiTriggerDefinition>,
    pub properties: Vec<String>,
    pub property_definitions: Vec<ScriptedGuiPropertyDefinition>,
    pub dynamic_lists: Vec<String>,
    pub dynamic_list_definitions: Vec<ScriptedGuiDynamicListDefinition>,
    pub ai_weights: Vec<String>,
    pub ai_enabled: bool,
    pub raw_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_definitions: Option<Vec<ScriptedGuiImageDefinition>>,
}

/// `GuiAnimationSourceManifest`: the manifest document plus where it was found. The document's
/// own fields stay a JSON object because the source graph only passes them through.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiAnimationSourceManifest {
    pub id: String,
    pub source_path: String,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    #[serde(flatten)]
    pub document: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiLocalisationValue {
    pub key: String,
    pub language: String,
    pub value: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiScriptedLocalisationChoice {
    pub localisation_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_expression: Option<String>,
    pub raw_source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiScriptedLocalisationDefinition {
    pub id: String,
    pub name: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub localisation_keys: Vec<String>,
    pub choices: Vec<GuiScriptedLocalisationChoice>,
    pub raw_source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSourceGraph {
    pub complete: bool,
    pub skipped_source_count: u64,
    /// `IndexSkippedSource` records, passed through as the index wrote them.
    pub skipped_sources: Vec<Value>,
    pub skipped_possible_symbol_kinds: Vec<String>,
    pub nodes: Vec<GuiSourceNode>,
    pub edges: Vec<GuiSourceEdge>,
    pub elements: Vec<GuiElementDefinition>,
    pub sprites: Vec<GuiSpriteDefinition>,
    pub fonts: Vec<GuiFontDefinition>,
    pub text_colours: BTreeMap<String, String>,
    pub scripted_guis: Vec<ScriptedGuiDefinition>,
    pub animation_sources: Vec<GuiAnimationSourceManifest>,
    pub scripted_localisation: Vec<GuiScriptedLocalisationDefinition>,
    pub localisation: Vec<GuiLocalisationValue>,
    pub source_hashes: BTreeMap<String, String>,
    pub files_scanned: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}
