//! Preview scenario parsing: defaults, the date normal form and the aggregate budgets.
//!
//! Adapted from `src/hoi4_agent_tools/gui/scenario.ts` and the date and controls schemas of
//! `core/condition-schema.ts` (main b55a8aad). The MCP server has already checked the arguments
//! against the tool's input schema, so this fills defaults, refuses what the budgets refuse and
//! re-checks the ranges the TypeScript schema checks (`GUI_SCENARIO_INVALID` carries the first
//! violation). Zod's own wording is not reproduced.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::budget::{RENDER_MAX_DIMENSION, RenderDimensionLimits, render_dimension_violation};
use crate::error::GuiError;
use crate::limits::*;
use crate::types::*;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn blocked(code: &str, message: &str, entries: Vec<(&str, usize)>) -> GuiError {
    let details: Map<String, Value> = entries.into_iter().map(|(key, value)| (key.to_string(), json!(value))).collect();
    GuiError::with_details(code, message, details)
}

/// `assertGuiScenarioInputBudget`: list keys, rows, strings and keys of the raw input.
pub fn assert_gui_scenario_input_budget(input: &Value) -> Result<(), GuiError> {
    let Some(root) = input.as_object() else { return Ok(()) };
    if let Some(lists) = root.get("lists").and_then(Value::as_object) {
        if lists.len() > GUI_SCENARIO_MAX_LIST_KEYS {
            return Err(blocked(
                "GUI_SCENARIO_LIST_KEYS_BLOCKED",
                "GUI preview scenario exceeds the fixed list-key ceiling",
                vec![("listKeys", lists.len()), ("maximumListKeys", GUI_SCENARIO_MAX_LIST_KEYS)],
            ));
        }
        let mut rows = 0usize;
        for value in lists.values() {
            let Some(array) = value.as_array() else { continue };
            if array.len() > GUI_SCENARIO_MAX_ROWS - rows {
                return Err(blocked(
                    "GUI_SCENARIO_ROWS_BLOCKED",
                    "GUI preview scenario exceeds the fixed aggregate row ceiling",
                    vec![("rows", rows + array.len()), ("maximumRows", GUI_SCENARIO_MAX_ROWS)],
                ));
            }
            rows += array.len();
        }
    }
    let mut pending: Vec<&Value> = vec![input];
    let mut keys = 0usize;
    let mut string_characters = 0usize;
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => {
                let length = utf16_len(text);
                if length > GUI_SCENARIO_MAX_STRING_CHARACTERS - string_characters {
                    return Err(blocked(
                        "GUI_SCENARIO_STRINGS_BLOCKED",
                        "GUI preview scenario exceeds the fixed aggregate string ceiling",
                        vec![
                            ("stringCharacters", string_characters + length),
                            ("maximumStringCharacters", GUI_SCENARIO_MAX_STRING_CHARACTERS),
                        ],
                    ));
                }
                string_characters += length;
            }
            Value::Array(items) => pending.extend(items.iter().rev()),
            Value::Object(members) => {
                for (key, nested) in members {
                    if keys >= GUI_SCENARIO_MAX_KEYS {
                        return Err(blocked(
                            "GUI_SCENARIO_KEYS_BLOCKED",
                            "GUI preview scenario exceeds the fixed aggregate key ceiling",
                            vec![("keys", keys + 1), ("maximumKeys", GUI_SCENARIO_MAX_KEYS)],
                        ));
                    }
                    keys += 1;
                    let length = utf16_len(key);
                    if length > GUI_SCENARIO_MAX_STRING_CHARACTERS - string_characters {
                        return Err(blocked(
                            "GUI_SCENARIO_STRINGS_BLOCKED",
                            "GUI preview scenario exceeds the fixed aggregate string ceiling",
                            vec![
                                ("stringCharacters", string_characters + length),
                                ("maximumStringCharacters", GUI_SCENARIO_MAX_STRING_CHARACTERS),
                            ],
                        ));
                    }
                    string_characters += length;
                    pending.push(nested);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> GuiError {
    GuiError::new("GUI_SCENARIO_INVALID", message)
}

/// `GuiScenarioDateSchema`: `YYYY.M.D` or `YYYY-MM-DD`, written back as `Y.M.D` numbers.
pub fn normalize_scenario_date(value: &str) -> Result<String, GuiError> {
    let bad = || invalid("Use a valid YYYY.M.D or YYYY-MM-DD date");
    if utf16_len(value) > 16 {
        return Err(invalid("The date is longer than 16 characters"));
    }
    let parts: Vec<&str> = value.split(['.', '-']).collect();
    if parts.len() != 3 {
        return Err(bad());
    }
    let digits = |text: &str, max: usize| !text.is_empty() && text.len() <= max && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(parts[0], 4) || !digits(parts[1], 2) || !digits(parts[2], 2) {
        return Err(bad());
    }
    let year: u32 = parts[0].parse().map_err(|_| bad())?;
    let month: u32 = parts[1].parse().map_err(|_| bad())?;
    let day: u32 = parts[2].parse().map_err(|_| bad())?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year < 1 || !(1..=12).contains(&month) || day < 1 || day > days[(month - 1) as usize] {
        return Err(bad());
    }
    Ok(format!("{year}.{month}.{day}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolutionInput {
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ExpectationsInput {
    #[serde(default)]
    visible: Vec<String>,
    #[serde(default)]
    hidden: Vec<String>,
    #[serde(default)]
    contained_by: BTreeMap<String, String>,
    #[serde(default)]
    centered_on: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ScenarioInput {
    id: String,
    tooltip: Option<GuiTooltipDeclaration>,
    description: Option<String>,
    date: Option<String>,
    controls: Option<BTreeMap<String, String>>,
    resolution: Option<ResolutionInput>,
    ui_scale: Option<f64>,
    state: Option<GuiPreviewState>,
    language: Option<String>,
    animation_time_seconds: Option<f64>,
    visible_time_seconds: Option<f64>,
    country: Option<BTreeMap<String, Value>>,
    state_values: Option<BTreeMap<String, Value>>,
    scopes: Option<BTreeMap<String, Value>>,
    condition_results: Option<Vec<GuiConditionResult>>,
    #[serde(default)]
    variables: BTreeMap<String, f64>,
    #[serde(default)]
    flags: BTreeMap<String, bool>,
    closed_flags: Option<bool>,
    background: Option<GuiBackground>,
    #[serde(default)]
    lists: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    #[serde(default)]
    localisation: BTreeMap<String, String>,
    #[serde(default)]
    values: BTreeMap<String, Value>,
    #[serde(default)]
    scripted_gui: BTreeMap<String, Value>,
    #[serde(default)]
    visibility: BTreeMap<String, bool>,
    #[serde(default)]
    element_states: BTreeMap<String, GuiPreviewState>,
    #[serde(default)]
    selected_frames: BTreeMap<String, f64>,
    #[serde(default)]
    scroll_offsets: BTreeMap<String, f64>,
    #[serde(default)]
    gui_costs: BTreeMap<String, f64>,
    #[serde(default)]
    script_costs: BTreeMap<String, f64>,
    expectations: Option<ExpectationsInput>,
}

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    first_ok && id.len() <= 128 && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_language(language: &str) -> bool {
    language.strip_prefix("l_").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
}

fn in_range(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && value >= min && value <= max
}

/// `parsePreviewScenario`: validate, default and normalise a scenario.
pub fn parse_preview_scenario(input: &Value) -> Result<GuiPreviewScenario, GuiError> {
    assert_gui_scenario_input_budget(input)?;
    let parsed: ScenarioInput = serde_json::from_value(input.clone()).map_err(|error| invalid(error.to_string()))?;
    if !valid_id(&parsed.id) {
        return Err(invalid("id must be 1 to 128 characters of letters, digits, dots, underscores and hyphens"));
    }
    let resolution = match &parsed.resolution {
        None => GuiSize { width: 1920.0, height: 1080.0 },
        Some(resolution) => {
            let integral = |value: f64| value.fract() == 0.0;
            if !integral(resolution.width) || !integral(resolution.height) {
                return Err(invalid("resolution must be whole pixels"));
            }
            if !in_range(resolution.width, 320.0, RENDER_MAX_DIMENSION as f64)
                || !in_range(resolution.height, 200.0, RENDER_MAX_DIMENSION as f64)
            {
                return Err(invalid("resolution is outside 320x200 to the render ceiling"));
            }
            if let Some(violation) = render_dimension_violation(
                resolution.width as i64,
                resolution.height as i64,
                "GUI preview resolution",
                RenderDimensionLimits::default(),
            ) {
                return Err(invalid(format!("{}: {}", violation.code, violation.message)));
            }
            GuiSize { width: resolution.width, height: resolution.height }
        }
    };
    let ui_scale = parsed.ui_scale.unwrap_or(1.0);
    if !in_range(ui_scale, 0.25, 4.0) {
        return Err(invalid("uiScale must be between 0.25 and 4"));
    }
    let language = parsed.language.unwrap_or_else(|| "l_english".to_string());
    if !valid_language(&language) {
        return Err(invalid("language must look like l_english"));
    }
    let animation_time_seconds = parsed.animation_time_seconds.unwrap_or(0.0);
    if !in_range(animation_time_seconds, 0.0, 86_400.0) || parsed.visible_time_seconds.is_some_and(|v| !in_range(v, 0.0, 86_400.0)) {
        return Err(invalid("animation times must be between 0 and 86400 seconds"));
    }
    if parsed.description.as_deref().is_some_and(|text| utf16_len(text) > 500) {
        return Err(invalid("description is longer than 500 characters"));
    }
    if let Some(tooltip) = &parsed.tooltip {
        let max = RENDER_MAX_DIMENSION as f64;
        if tooltip.target.is_empty()
            || utf16_len(&tooltip.target) > 256
            || tooltip.x < 0.0
            || tooltip.y < 0.0
            || !(tooltip.width > 0.0 && tooltip.width <= max)
            || !(tooltip.padding >= 0.0 && tooltip.padding <= max / 2.0)
        {
            return Err(invalid("tooltip target, position, width or padding is out of range"));
        }
        if tooltip.padding * 2.0 >= tooltip.width {
            return Err(invalid("Tooltip padding must leave a positive text width."));
        }
    }
    let date = parsed.date.as_deref().map(normalize_scenario_date).transpose()?;
    if let Some(controls) = &parsed.controls {
        let key_ok = |key: &str| {
            !key.is_empty() && key.len() <= 9 && !key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit())
        };
        let value_ok = |value: &str| value.len() == 3 && value.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if controls.len() > 2_048 || controls.iter().any(|(key, value)| !key_ok(key) || !value_ok(value)) {
            return Err(invalid("controls must map state ids to three-character controller tags"));
        }
    }
    if parsed.selected_frames.values().any(|v| !(v.fract() == 0.0 && *v >= 0.0))
        || parsed.scroll_offsets.values().any(|v| *v < 0.0 || !v.is_finite())
    {
        return Err(invalid("selectedFrames and scrollOffsets must not be negative"));
    }
    if parsed.lists.values().any(|rows| rows.len() > GUI_SCENARIO_MAX_ROWS)
        || parsed.condition_results.as_ref().is_some_and(|results| results.len() > 10_000)
    {
        return Err(invalid("a list exceeds its row ceiling"));
    }
    let expectations = parsed.expectations.unwrap_or(ExpectationsInput {
        visible: vec![],
        hidden: vec![],
        contained_by: BTreeMap::new(),
        centered_on: BTreeMap::new(),
    });
    let scenario = GuiPreviewScenario {
        id: parsed.id,
        tooltip: parsed.tooltip,
        date,
        controls: parsed.controls,
        description: parsed.description,
        resolution,
        ui_scale,
        state: parsed.state.unwrap_or(GuiPreviewState::Normal),
        language,
        animation_time_seconds,
        visible_time_seconds: parsed.visible_time_seconds,
        country: parsed.country,
        state_values: parsed.state_values,
        scopes: parsed.scopes,
        condition_results: parsed.condition_results,
        variables: parsed.variables,
        flags: parsed.flags,
        closed_flags: parsed.closed_flags,
        background: parsed.background,
        lists: parsed.lists,
        localisation: parsed.localisation,
        values: parsed.values,
        scripted_gui: parsed.scripted_gui,
        visibility: parsed.visibility,
        element_states: parsed.element_states,
        selected_frames: parsed.selected_frames,
        scroll_offsets: parsed.scroll_offsets,
        gui_costs: parsed.gui_costs,
        script_costs: parsed.script_costs,
        expectations: GuiScenarioExpectations {
            visible: expectations.visible,
            hidden: expectations.hidden,
            contained_by: expectations.contained_by,
            centered_on: expectations.centered_on,
        },
    };
    check_aggregate_budget(&scenario)?;
    Ok(scenario)
}

/// The `superRefine` of the scenario body: aggregate rows, keys and string characters of the
/// parsed scenario, defaults included.
fn check_aggregate_budget(scenario: &GuiPreviewScenario) -> Result<(), GuiError> {
    if scenario.lists.len() > GUI_SCENARIO_MAX_LIST_KEYS {
        return Err(invalid(format!(
            "GUI_SCENARIO_LIST_KEYS_BLOCKED: scenario lists exceed {GUI_SCENARIO_MAX_LIST_KEYS} keys"
        )));
    }
    if scenario.lists.values().map(Vec::len).sum::<usize>() > GUI_SCENARIO_MAX_ROWS {
        return Err(invalid(format!(
            "GUI_SCENARIO_ROWS_BLOCKED: scenario lists exceed {GUI_SCENARIO_MAX_ROWS} aggregate rows"
        )));
    }
    let value = serde_json::to_value(scenario).unwrap_or(Value::Null);
    let mut pending: Vec<&Value> = vec![&value];
    let mut key_count = 0usize;
    let mut string_characters = 0usize;
    while let Some(next) = pending.pop() {
        match next {
            Value::String(text) => string_characters += utf16_len(text),
            Value::Array(items) => pending.extend(items.iter().rev()),
            Value::Object(members) => {
                for (key, nested) in members {
                    key_count += 1;
                    string_characters += utf16_len(key);
                    pending.push(nested);
                }
            }
            _ => {}
        }
    }
    if key_count > GUI_SCENARIO_MAX_KEYS {
        return Err(invalid(format!("GUI_SCENARIO_KEYS_BLOCKED: scenario exceeds {GUI_SCENARIO_MAX_KEYS} aggregate keys")));
    }
    if string_characters > GUI_SCENARIO_MAX_STRING_CHARACTERS {
        return Err(invalid(format!(
            "GUI_SCENARIO_STRINGS_BLOCKED: scenario exceeds {GUI_SCENARIO_MAX_STRING_CHARACTERS} aggregate string characters"
        )));
    }
    Ok(())
}

pub fn default_preview_scenario(id: &str) -> Result<GuiPreviewScenario, GuiError> {
    parse_preview_scenario(&json!({ "id": id }))
}

/// `GuiGeneratedScenarioOptions` after `parseGeneratedScenarioOptions`.
#[derive(Clone, Debug, PartialEq)]
pub struct GuiGeneratedScenarioOptions {
    pub enabled: bool,
    pub count: u32,
    pub seed: String,
    pub id_prefix: String,
    pub preserve_placeholder: bool,
    pub numeric_minimum: f64,
    pub numeric_maximum: f64,
    pub integer_values: bool,
    pub list_rows_minimum: u32,
    pub list_rows_maximum: u32,
    pub true_probability: f64,
    pub visibility: String,
    pub element_states: String,
    pub text_samples: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GeneratedInput {
    enabled: Option<bool>,
    count: Option<f64>,
    seed: Option<String>,
    id_prefix: Option<String>,
    preserve_placeholder: Option<bool>,
    numeric_minimum: Option<f64>,
    numeric_maximum: Option<f64>,
    integer_values: Option<bool>,
    list_rows_minimum: Option<f64>,
    list_rows_maximum: Option<f64>,
    true_probability: Option<f64>,
    visibility: Option<String>,
    element_states: Option<String>,
    text_samples: Option<Vec<String>>,
}

pub fn parse_generated_scenario_options(input: &Value) -> Result<GuiGeneratedScenarioOptions, GuiError> {
    let parsed: GeneratedInput = serde_json::from_value(input.clone()).map_err(|error| invalid(error.to_string()))?;
    let whole = |value: f64, min: f64, max: f64| value.fract() == 0.0 && in_range(value, min, max);
    let count = parsed.count.unwrap_or(1.0);
    let rows_minimum = parsed.list_rows_minimum.unwrap_or(1.0);
    let rows_maximum = parsed.list_rows_maximum.unwrap_or(5.0);
    if !whole(count, 1.0, 16.0) || !whole(rows_minimum, 0.0, 100.0) || !whole(rows_maximum, 0.0, 100.0) {
        return Err(invalid("count and list row counts must be whole numbers in range"));
    }
    let seed = parsed.seed.unwrap_or_else(|| "auto".to_string());
    if seed.is_empty() || utf16_len(&seed) > 256 {
        return Err(invalid("seed must be 1 to 256 characters"));
    }
    let id_prefix = parsed.id_prefix.unwrap_or_else(|| "generated".to_string());
    if !valid_id(&id_prefix) || id_prefix.len() > 64 {
        return Err(invalid("idPrefix must be 1 to 64 characters of letters, digits, dots, underscores and hyphens"));
    }
    let numeric_minimum = parsed.numeric_minimum.unwrap_or(0.0);
    let numeric_maximum = parsed.numeric_maximum.unwrap_or(100.0);
    if !in_range(numeric_minimum, -1e9, 1e9) || !in_range(numeric_maximum, -1e9, 1e9) {
        return Err(invalid("numeric bounds must be within a billion"));
    }
    let true_probability = parsed.true_probability.unwrap_or(0.7);
    if !in_range(true_probability, 0.0, 1.0) {
        return Err(invalid("trueProbability must be between 0 and 1"));
    }
    let visibility = parsed.visibility.unwrap_or_else(|| "varied".to_string());
    let element_states = parsed.element_states.unwrap_or_else(|| "normal".to_string());
    if !["show-all", "varied"].contains(&visibility.as_str()) || !["normal", "varied"].contains(&element_states.as_str()) {
        return Err(invalid("visibility or elementStates is not a known mode"));
    }
    let text_samples = parsed.text_samples.unwrap_or_else(|| {
        ["Operational", "Ready", "Stable", "Available", "In Progress"].iter().map(|s| s.to_string()).collect()
    });
    if text_samples.is_empty() || text_samples.len() > 64 || text_samples.iter().any(|s| s.is_empty() || utf16_len(s) > 128) {
        return Err(invalid("textSamples must hold 1 to 64 samples of 1 to 128 characters"));
    }
    if numeric_maximum < numeric_minimum {
        return Err(invalid("numericMaximum must be greater than or equal to numericMinimum"));
    }
    if rows_maximum < rows_minimum {
        return Err(invalid("listRowsMaximum must be greater than or equal to listRowsMinimum"));
    }
    Ok(GuiGeneratedScenarioOptions {
        enabled: parsed.enabled.unwrap_or(true),
        count: count as u32,
        seed,
        id_prefix,
        preserve_placeholder: parsed.preserve_placeholder.unwrap_or(false),
        numeric_minimum,
        numeric_maximum,
        integer_values: parsed.integer_values.unwrap_or(true),
        list_rows_minimum: rows_minimum as u32,
        list_rows_maximum: rows_maximum as u32,
        true_probability,
        visibility,
        element_states,
        text_samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_every_default() {
        let scenario = default_preview_scenario("normal").unwrap();
        assert_eq!(scenario.resolution, GuiSize { width: 1920.0, height: 1080.0 });
        assert_eq!(scenario.ui_scale, 1.0);
        assert_eq!(scenario.state, GuiPreviewState::Normal);
        assert_eq!(scenario.language, "l_english");
        let value = serde_json::to_value(&scenario).unwrap();
        assert_eq!(value["expectations"], json!({ "visible": [], "hidden": [], "containedBy": {}, "centeredOn": {} }));
        assert!(value.get("date").is_none());
    }

    #[test]
    fn writes_the_date_in_its_normal_form_and_refuses_an_impossible_one() {
        assert_eq!(normalize_scenario_date("1936-01-05").unwrap(), "1936.1.5");
        assert_eq!(normalize_scenario_date("1936.1.5").unwrap(), "1936.1.5");
        assert_eq!(normalize_scenario_date("1940.2.29").unwrap(), "1940.2.29");
        assert!(normalize_scenario_date("1939.2.29").is_err());
        assert!(normalize_scenario_date("1936.13.1").is_err());
        assert!(normalize_scenario_date("tomorrow").is_err());
    }

    #[test]
    fn refuses_unknown_fields_and_bad_ranges() {
        assert!(parse_preview_scenario(&json!({ "id": "a", "surprise": 1 })).is_err());
        assert!(parse_preview_scenario(&json!({ "id": "a", "uiScale": 9 })).is_err());
        assert!(parse_preview_scenario(&json!({ "id": "-a" })).is_err());
        assert!(parse_preview_scenario(&json!({ "id": "a", "resolution": { "width": 100, "height": 100 } })).is_err());
        assert!(parse_preview_scenario(&json!({ "id": "a", "language": "english" })).is_err());
    }

    #[test]
    fn the_row_budget_refuses_an_oversized_list_set() {
        let rows: Vec<Value> = (0..10_001).map(|_| json!({})).collect();
        let error = parse_preview_scenario(&json!({ "id": "a", "lists": { "x": rows } })).unwrap_err();
        assert_eq!(error.code, "GUI_SCENARIO_ROWS_BLOCKED");
    }

    #[test]
    fn generated_options_default_and_check_their_order() {
        let options = parse_generated_scenario_options(&json!({})).unwrap();
        assert_eq!((options.count, options.numeric_maximum, options.list_rows_maximum), (1, 100.0, 5));
        assert!(parse_generated_scenario_options(&json!({ "numericMinimum": 5, "numericMaximum": 1 })).is_err());
    }
}
