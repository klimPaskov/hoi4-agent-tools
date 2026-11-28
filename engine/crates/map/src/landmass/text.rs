//! Text the island writes (packet T4): state and strategic-region files, `definition.csv` rows
//! and appended lines. Existing bytes are kept exactly; only whole lines are appended, and a
//! changed `definition.csv` row changes only its `coastal` field.
//!
//! The state and region files follow `compileState` (`src/hoi4_agent_tools/map/operations.ts`)
//! and the strategic-region writer of `generateWorld` (`src/hoi4_agent_tools/map/world.ts`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::mask::refuse;
use crate::model::MapError;
use crate::positions::to_fixed;

/// The newline a file uses: CRLF when its first line ends with one, else LF.
pub fn newline_of(bytes: &[u8]) -> &'static str {
    match bytes.iter().position(|&b| b == b'\n') {
        Some(at) if at > 0 && bytes[at - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// `bytes` with `lines` appended in the file's own newline style; a last line without a newline
/// gets one first.
pub fn append_lines(bytes: &[u8], lines: &[String]) -> Vec<u8> {
    let newline = newline_of(bytes);
    let mut out = bytes.to_vec();
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(newline.as_bytes());
    }
    for line in lines {
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(newline.as_bytes());
    }
    out
}

/// `bytes` with `lines` inserted before the first line that starts with `marker` (the `-1;-1;...`
/// terminator of `adjacencies.csv`), or appended when there is none.
pub fn insert_before_marker(bytes: &[u8], marker: &str, lines: &[String]) -> Vec<u8> {
    let newline = newline_of(bytes);
    let mut start = 0usize;
    while start < bytes.len() {
        let end = bytes[start..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |at| start + at + 1);
        if bytes[start..end].starts_with(marker.as_bytes()) {
            let mut out = bytes[..start].to_vec();
            for line in lines {
                out.extend_from_slice(line.as_bytes());
                out.extend_from_slice(newline.as_bytes());
            }
            out.extend_from_slice(&bytes[start..]);
            return out;
        }
        start = end;
    }
    append_lines(bytes, lines)
}

/// `definition.csv` with the `coastal` field (the sixth) of the rows in `coastal` set to the given
/// flag, every other byte kept. Rows are matched by their id field.
pub fn set_coastal(bytes: &[u8], coastal: &BTreeMap<i64, bool>) -> Result<Vec<u8>, MapError> {
    if coastal.is_empty() {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::with_capacity(bytes.len() + coastal.len());
    let mut left: BTreeSet<i64> = coastal.keys().copied().collect();
    let mut start = 0usize;
    while start < bytes.len() {
        let end = bytes[start..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |at| start + at + 1);
        let line = &bytes[start..end];
        let id = line.iter().position(|&b| b == b';').and_then(|at| std::str::from_utf8(&line[..at]).ok()).and_then(|s| s.trim().parse::<i64>().ok());
        match id.filter(|id| left.contains(id)) {
            Some(id) => {
                let fields: Vec<usize> = line.iter().enumerate().filter(|(_, b)| **b == b';').map(|(i, _)| i).collect();
                if fields.len() < 6 {
                    return Err(refuse(
                        "MAP_LANDMASS_SOURCE_UNSAFE",
                        format!("definition.csv row of province {id} has too few fields to set its coastal flag"),
                        json!({ "province": id }),
                    ));
                }
                out.extend_from_slice(&line[..=fields[4]]);
                out.extend_from_slice(if coastal[&id] { b"true" } else { b"false" });
                out.extend_from_slice(&line[fields[5]..]);
                left.remove(&id);
            }
            None => out.extend_from_slice(line),
        }
        start = end;
    }
    if let Some(id) = left.first() {
        return Err(refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("definition.csv has no row for province {id}"), json!({ "province": id })));
    }
    Ok(out)
}

/// `numberText`: an integer as such, else up to six decimals without trailing zeros.
pub fn number_text(value: f64) -> Result<String, MapError> {
    if !value.is_finite() {
        return Err(MapError::new("MAP_NUMBER_INVALID", "Map values must be finite", json!({ "value": value.to_string() })));
    }
    if value.fract() == 0.0 && value.abs() < 9e15 {
        return Ok(format!("{}", value as i64));
    }
    let text = to_fixed(value, 6);
    Ok(text.trim_end_matches('0').trim_end_matches('.').to_string())
}

/// `quote`.
pub fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `slug` of `world.ts`: letters, digits, spaces, `_` and `-`, trimmed; `fallback` when empty.
pub fn slug(value: &str, fallback: &str) -> String {
    let kept: String = value.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-')).collect();
    let trimmed = kept.trim();
    let text = if trimmed.is_empty() { fallback } else { trimmed };
    text.chars().take(80).collect()
}

/// A new state.
#[derive(Clone, Debug, PartialEq)]
pub struct StateDraft {
    pub id: i64,
    pub provinces: Vec<i64>,
    pub owner: Option<String>,
    pub manpower: f64,
    pub category: String,
    pub buildings: BTreeMap<String, f64>,
    pub victory_points: Vec<(i64, f64)>,
}

/// The state file, in the layout of `compileState`.
pub fn state_text(state: &StateDraft, newline: &str) -> Result<String, MapError> {
    let mut history: Vec<String> = Vec::new();
    if let Some(owner) = &state.owner {
        history.push(format!("\t\towner = {owner}"));
        history.push(format!("\t\tadd_core_of = {owner}"));
    }
    let mut points = state.victory_points.clone();
    points.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    for (province, value) in points {
        history.push(format!("\t\tvictory_points = {{ {province} {} }}", number_text(value)?));
    }
    if !state.buildings.is_empty() {
        let mut rows = Vec::new();
        for (key, value) in &state.buildings {
            rows.push(format!("\t\t\t{key} = {}", number_text(*value)?));
        }
        history.push(format!("\t\tbuildings = {{{newline}{}{newline}\t\t}}", rows.join(newline)));
    }
    let history = if history.is_empty() { "{ }".to_string() } else { format!("{{{newline}{}{newline}\t}}", history.join(newline)) };
    let mut provinces = state.provinces.clone();
    provinces.sort_unstable();
    provinces.dedup();
    let list = provinces.iter().map(i64::to_string).collect::<Vec<_>>().join(" ");
    let lines = [
        "state = {".to_string(),
        format!("\tid = {}", state.id),
        format!("\tname = {}", quote(&format!("STATE_{}", state.id))),
        format!("\tmanpower = {}", number_text(state.manpower)?),
        format!("\tstate_category = {}", state.category),
        format!("\tprovinces = {{{newline}\t\t{list}{newline}\t}}"),
        format!("\thistory = {history}"),
        "}".to_string(),
    ];
    Ok(format!("{}{newline}", lines.join(newline)))
}

/// The strategic region file, in the layout of `generateWorld`'s region writer.
pub fn region_text(id: i64, provinces: &[i64], weather: &str, newline: &str) -> String {
    let mut members = provinces.to_vec();
    members.sort_unstable();
    let lines = [
        "strategic_region={".to_string(),
        format!("\tid={id}"),
        format!("\tname=\"STRATEGICREGION_{id}\""),
        "\tprovinces={".to_string(),
        format!("\t\t{} ", members.iter().map(i64::to_string).collect::<Vec<_>>().join(" ")),
        "\t}".to_string(),
        weather.replace('\n', newline),
        "}".to_string(),
        String::new(),
    ];
    lines.join(newline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_in_the_file_newline() {
        assert_eq!(append_lines(b"a\r\nb", &["c".into()]), b"a\r\nb\r\nc\r\n");
        assert_eq!(append_lines(b"a\n", &["c".into()]), b"a\nc\n");
        assert_eq!(append_lines(b"", &["c".into()]), b"c\n");
    }

    #[test]
    fn inserts_before_the_terminator() {
        let out = insert_before_marker(b"From;To\r\n1;2;sea\r\n-1;-1;;-1\r\n", "-1;", &["3;4;sea".into()]);
        assert_eq!(out, b"From;To\r\n1;2;sea\r\n3;4;sea\r\n-1;-1;;-1\r\n");
    }

    #[test]
    fn sets_only_the_coastal_field() {
        let source = b"0;0;0;0;land;false;unknown;0\r\n7;1;2;3;sea;false;ocean;0\r\n";
        let out = set_coastal(source, &BTreeMap::from([(7, true)])).unwrap();
        assert_eq!(out, b"0;0;0;0;land;false;unknown;0\r\n7;1;2;3;sea;true;ocean;0\r\n");
        assert_eq!(set_coastal(&out, &BTreeMap::from([(7, false)])).unwrap(), source);
        assert_eq!(set_coastal(source, &BTreeMap::from([(9, true)])).unwrap_err().code, "MAP_LANDMASS_SOURCE_UNSAFE");
    }

    #[test]
    fn numbers_follow_number_text() {
        assert_eq!(number_text(3.0).unwrap(), "3");
        assert_eq!(number_text(0.25).unwrap(), "0.25");
        assert_eq!(number_text(1.0 / 3.0).unwrap(), "0.333333");
        assert!(number_text(f64::NAN).is_err());
    }

    #[test]
    fn state_file_layout() {
        let state = StateDraft {
            id: 9,
            provinces: vec![12, 11],
            owner: Some("ABC".into()),
            manpower: 2000.0,
            category: "rural".into(),
            buildings: BTreeMap::from([("infrastructure".into(), 1.0)]),
            victory_points: vec![(11, 5.0)],
        };
        let text = state_text(&state, "\n").unwrap();
        assert!(text.starts_with("state = {\n\tid = 9\n\tname = \"STATE_9\"\n\tmanpower = 2000\n\tstate_category = rural\n\tprovinces = {\n\t\t11 12\n\t}\n"));
        assert!(
            text.contains(
                "\t\towner = ABC\n\t\tadd_core_of = ABC\n\t\tvictory_points = { 11 5 }\n\t\tbuildings = {\n\t\t\tinfrastructure = 1\n\t\t}\n\t}\n}\n"
            )
        );
    }
}
