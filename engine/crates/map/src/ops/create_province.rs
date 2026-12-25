//! `create_province` (and `split_province`): a new province cut out of an existing one by exact
//! geometry. Ported from `src/hoi4_agent_tools/map/operations.ts` (`selectedPixels`,
//! `rasterMaskPixels`, `pointInEvenOddPolygon`, `definitionFromOperation`,
//! `requireSplitProvincePolicy`, `applySplitProvince`).

use hoi4_core::canonical::sha256_hex;
use serde_json::{Value, json};

use super::Op;
use super::states::region_membership_id;
use crate::model::{MapError, MapIndex};
use crate::parse::bmp::Rgb;
use crate::parse::records::ProvinceDefinition;
use crate::quality::allocation::allocate_province;
use crate::tool::inspect::MAP_SELECTED_PIXEL_LIMIT;
use crate::write::changes::{Changes, current_index};
use crate::write::plan::ChangedBounds;
use crate::write::state::{PatchFields, clone_state, commit_region, commit_state, unique_sorted};

const MASK_CELL_LIMIT: i64 = 20_000_000;
const POLYGON_WORK_LIMIT: i64 = 50_000_000;

fn outside_source(x: i64, y: i64, province: i64, message: &str) -> MapError {
    MapError::new("MAP_GEOMETRY_OUTSIDE_SOURCE", message, json!({ "x": x, "y": y, "provinceId": province }))
}

fn assert_budget(selected: i64, source: &str) -> Result<(), MapError> {
    let maximum = MAP_SELECTED_PIXEL_LIMIT;
    let message = match u64::try_from(selected) {
        Err(_) => format!("{source} declares an invalid selected-pixel count"),
        Ok(count) if count > maximum => format!("{source} exceeds the fixed selected-pixel memory budget"),
        Ok(_) => return Ok(()),
    };
    let mut details = json!({ "source": source, "selectedPixels": selected, "maximumSelectedPixels": maximum });
    if selected >= 0 {
        details["maximumOffsetBytes"] = json!(maximum * 4);
    }
    Err(MapError::new("MAP_SELECTED_PIXEL_BUDGET_BLOCKED", message, details))
}

/// An integer coordinate of a geometry value.
fn integer(value: &Value) -> Option<i64> {
    value.as_f64().filter(|v| v.fract() == 0.0).map(|v| v as i64)
}

/// The province raster a selection reads.
struct Source<'a> {
    ids: &'a [i32],
    width: i64,
    height: i64,
    province: i64,
}

impl Source<'_> {
    fn holds(&self, offset: usize) -> bool {
        i64::from(self.ids[offset]) == self.province
    }
}

/// Canonical Base64 (padded, no spare bits), or `None`.
fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let bytes = data.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let padding = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if padding > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0u32);
    for &b in &bytes[..bytes.len() - padding] {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    ((bits & ((1 << held) - 1)) == 0).then_some(out)
}

/// `rasterMaskPixels`.
fn mask_pixels(source: &Source<'_>, geometry: &Value) -> Result<Vec<usize>, MapError> {
    let count = integer(&geometry["selectedPixelCount"]).unwrap_or(-1);
    assert_budget(count, "Raster-mask geometry")?;
    let (width, height) = (integer(&geometry["width"]), integer(&geometry["height"]));
    let (x, y) = (integer(&geometry["origin"]["x"]), integer(&geometry["origin"]["y"]));
    let rectangle = match (width, height, x, y) {
        (Some(w), Some(h), Some(x), Some(y)) if w > 0 && h > 0 && x >= 0 && y >= 0 && x + w <= source.width && y + h <= source.height => Some((w, h, x, y)),
        _ => None,
    };
    let Some((width, height, x0, y0)) = rectangle else {
        return Err(MapError::new(
            "MAP_RASTER_MASK_DIMENSIONS_MISMATCH",
            "Raster-mask dimensions and origin must describe a positive rectangle inside the active province raster",
            json!({
                "mask": { "width": geometry["width"], "height": geometry["height"], "origin": geometry["origin"] },
                "raster": { "width": source.width, "height": source.height },
            }),
        ));
    };
    let cells = width * height;
    if cells > MASK_CELL_LIMIT {
        return Err(MapError::new(
            "MAP_RASTER_MASK_DIMENSIONS_MISMATCH",
            "Raster-mask dimensions exceed the supported exact-pixel limit",
            json!({ "width": width, "height": height, "maximumCells": MASK_CELL_LIMIT }),
        ));
    }
    let data = geometry["data"].as_str().unwrap_or_default();
    let encoding = || MapError::plain("MAP_RASTER_MASK_ENCODING_INVALID", "Raster-mask data must be canonical Base64");
    let shape = data.trim_end_matches('=');
    if data.is_empty()
        || !data.len().is_multiple_of(4)
        || data.len() - shape.len() > 2
        || !shape.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Err(encoding());
    }
    let decoded = decode_base64(data);
    let Some(bytes) = decoded.filter(|b| b.len() as i64 == cells) else {
        let actual = data.len() / 4 * 3 - (data.len() - shape.len());
        return Err(MapError::new(
            "MAP_RASTER_MASK_DIMENSIONS_MISMATCH",
            "Raster-mask byte length must equal width multiplied by height",
            json!({ "expectedBytes": cells, "actualBytes": actual }),
        ));
    };
    if bytes.iter().any(|&b| b > 1) {
        return Err(MapError::plain("MAP_RASTER_MASK_ENCODING_INVALID", "Raster-mask bytes must contain only canonical 0 or 1 cell values"));
    }
    let selected: i64 = bytes.iter().map(|&b| i64::from(b)).sum();
    let expected = geometry["sha256"].as_str().unwrap_or_default();
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(MapError::new(
            "MAP_RASTER_MASK_HASH_MISMATCH",
            "Raster-mask SHA-256 does not match its decoded exact-pixel payload",
            json!({ "expected": expected, "actual": actual }),
        ));
    }
    if count != selected {
        return Err(MapError::new(
            "MAP_RASTER_MASK_COUNT_MISMATCH",
            "Raster-mask selected-pixel count does not match its decoded payload",
            json!({ "expected": count, "actual": selected }),
        ));
    }
    let mut result = Vec::with_capacity(selected as usize);
    for local_y in 0..height {
        for local_x in 0..width {
            if bytes[(local_y * width + local_x) as usize] == 1 {
                result.push(((y0 + local_y) * source.width + (x0 + local_x)) as usize);
            }
        }
    }
    Ok(result)
}

/// `pointInEvenOddPolygon`.
fn inside_polygon(x: f64, y: f64, points: &[(i64, i64)]) -> bool {
    let mut inside = false;
    let mut previous = points.len() - 1;
    for (current, &(ax, ay)) in points.iter().enumerate() {
        let (bx, by) = points[previous];
        let (ax, ay, bx, by) = (ax as f64, ay as f64, bx as f64, by as f64);
        if (ay > y) != (by > y) && x < ((bx - ax) * (y - ay)) / (by - ay) + ax {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

fn polygon_pixels(source: &Source<'_>, geometry: &Value) -> Result<Vec<usize>, MapError> {
    let raw = geometry["points"].as_array().map_or(&[][..], Vec::as_slice);
    if raw.len() < 3 {
        return Err(MapError::plain("MAP_POLYGON_INVALID", "Province polygon requires at least three points"));
    }
    if geometry["fillRule"].as_str() != Some("even-odd") {
        return Err(MapError::new(
            "MAP_POLYGON_FILL_RULE_UNSUPPORTED",
            "Province polygon geometry requires the explicit even-odd fill rule",
            json!({ "fillRule": geometry["fillRule"] }),
        ));
    }
    let mut points = Vec::with_capacity(raw.len());
    for (vertex_index, point) in raw.iter().enumerate() {
        let (Some(x), Some(y)) = (integer(&point["x"]), integer(&point["y"])) else {
            return Err(MapError::new(
                "MAP_POLYGON_INVALID",
                "Province polygon vertices must use integer raster-boundary coordinates",
                json!({ "vertexIndex": vertex_index, "vertex": point }),
            ));
        };
        if !(0..=source.width).contains(&x) || !(0..=source.height).contains(&y) {
            return Err(MapError::new(
                "MAP_GEOMETRY_OUT_OF_BOUNDS",
                "Province polygon vertex is outside the active raster boundary coordinates",
                json!({ "vertexIndex": vertex_index, "vertex": point, "allowed": { "minX": 0, "minY": 0, "maxX": source.width, "maxY": source.height } }),
            ));
        }
        points.push((x, y));
    }
    let min_x = points.iter().map(|p| p.0).min().unwrap_or(0);
    let max_x = points.iter().map(|p| p.0).max().unwrap_or(0) - 1;
    let min_y = points.iter().map(|p| p.1).min().unwrap_or(0);
    let max_y = points.iter().map(|p| p.1).max().unwrap_or(0) - 1;
    let cells = (max_x - min_x + 1).max(0) * (max_y - min_y + 1).max(0);
    if cells.saturating_mul(points.len() as i64) > POLYGON_WORK_LIMIT {
        return Err(MapError::plain("MAP_POLYGON_WORK_LIMIT", "Province polygon exceeds the configured geometry work budget"));
    }
    let mut result = Vec::new();
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            if !inside_polygon(x as f64 + 0.5, y as f64 + 0.5, &points) {
                continue;
            }
            if result.len() as u64 >= MAP_SELECTED_PIXEL_LIMIT {
                assert_budget(result.len() as i64 + 1, "Polygon geometry")?;
            }
            let offset = (y * source.width + x) as usize;
            if !source.holds(offset) {
                return Err(outside_source(x, y, source.province, "Every selected pixel must belong to the source province"));
            }
            result.push(offset);
        }
    }
    Ok(result)
}

/// `selectedPixels`: the pixel offsets the geometry selects inside the source province.
fn selected_pixels(index: &MapIndex, province: i64, geometry: &Value) -> Result<Vec<usize>, MapError> {
    let Some(raster) = index.raster.as_ref() else {
        return Err(MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province geometry requires provinces.bmp"));
    };
    let source = Source { ids: &raster.inner.province_ids, width: i64::from(raster.width()), height: i64::from(raster.height()), province };
    match geometry["kind"].as_str() {
        Some("pixels") => {
            let pixels = geometry["pixels"].as_array().map_or(&[][..], Vec::as_slice);
            assert_budget(pixels.len() as i64, "Explicit pixel geometry")?;
            let mut offsets = Vec::with_capacity(pixels.len());
            for point in pixels {
                let inside = integer(&point["x"]).zip(integer(&point["y"])).filter(|&(x, y)| x >= 0 && y >= 0 && x < source.width && y < source.height);
                let Some((x, y)) = inside else {
                    return Err(MapError::new("MAP_GEOMETRY_OUT_OF_BOUNDS", "Province geometry contains an out-of-bounds pixel", point.clone()));
                };
                let offset = (y * source.width + x) as usize;
                if !source.holds(offset) {
                    let mut details = point.clone();
                    details["provinceId"] = json!(province);
                    return Err(MapError::new("MAP_GEOMETRY_OUTSIDE_SOURCE", "Every selected pixel must belong to the source province", details));
                }
                offsets.push(offset);
            }
            offsets.sort_unstable();
            offsets.dedup();
            Ok(offsets)
        }
        Some("rectangle") => {
            let (x0, y0) = (integer(&geometry["origin"]["x"]), integer(&geometry["origin"]["y"]));
            let (width, height) = (integer(&geometry["width"]), integer(&geometry["height"]));
            let rectangle = match (x0, y0, width, height) {
                (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 && x >= 0 && y >= 0 && x + w <= source.width && y + h <= source.height => {
                    Some((x, y, w, h))
                }
                _ => None,
            };
            let Some((x0, y0, width, height)) = rectangle else {
                return Err(MapError::new(
                    "MAP_GEOMETRY_OUT_OF_BOUNDS",
                    "Province rectangle must be a positive integer rectangle inside the active raster",
                    json!({
                        "origin": geometry["origin"],
                        "width": geometry["width"],
                        "height": geometry["height"],
                        "raster": { "width": source.width, "height": source.height },
                    }),
                ));
            };
            assert_budget(width * height, "Rectangle geometry")?;
            let mut offsets = Vec::with_capacity((width * height) as usize);
            for y in y0..y0 + height {
                for x in x0..x0 + width {
                    let offset = (y * source.width + x) as usize;
                    if !source.holds(offset) {
                        return Err(outside_source(x, y, province, "Every rectangle pixel must belong to the source province"));
                    }
                    offsets.push(offset);
                }
            }
            Ok(offsets)
        }
        Some("mask") => {
            let offsets = mask_pixels(&source, geometry)?;
            if let Some(&offset) = offsets.iter().find(|&&offset| !source.holds(offset)) {
                let (x, y) = (offset as i64 % source.width, offset as i64 / source.width);
                return Err(outside_source(x, y, province, "Every selected pixel must belong to the source province"));
            }
            Ok(offsets)
        }
        _ => polygon_pixels(&source, geometry),
    }
}

/// `definitionFromOperation`.
fn definition_from(source: &ProvinceDefinition, operation: &Value, id: i64, allocated: Rgb, line: usize) -> ProvinceDefinition {
    let policy = &operation["definition"];
    let inherit = policy.is_null() || policy["method"].as_str() == Some("inherit-source");
    let values = if inherit { &policy["overrides"] } else { &policy["value"] };
    let mut definition = source.clone();
    definition.id = id;
    definition.line = line;
    definition.color = values.get("color").map_or(allocated, |color| {
        let channel = |key: &str| color[key].as_u64().and_then(|v| u8::try_from(v).ok()).unwrap_or(0);
        Rgb { r: channel("r"), g: channel("g"), b: channel("b") }
    });
    if let Some(kind) = values["type"].as_str() {
        definition.kind = kind.to_string();
    }
    if let Some(coastal) = values["coastal"].as_bool() {
        definition.coastal = coastal;
    }
    if let Some(terrain) = values["terrain"].as_str() {
        definition.terrain = terrain.to_string();
    }
    if let Some(continent) = values["continent"].as_i64() {
        definition.continent = continent;
    }
    definition
}

/// `requireSplitProvincePolicy`.
fn require_policy(op: &Op, source: &ProvinceDefinition) -> Result<(), MapError> {
    let requested = &op.raw["distribution"];
    if op.kind == "create_province" && (requested.is_null() || requested.as_str() == Some("inherit-source")) {
        return Ok(());
    }
    let is = |key: &str, value: &str| requested[key].as_str() == Some(value);
    let retained = ["victoryPoints", "provinceBuildings", "ports", "supplyNodes", "railways", "adjacencies", "positions", "entityLocators"];
    let state = if source.kind == "land" { "inherit-source" } else { "none" };
    if is("strategicRegion", "inherit-source") && retained.iter().all(|key| is(key, "retain-source")) && is("state", state) {
        return Ok(());
    }
    Err(MapError::plain(
        "MAP_PROVINCE_DISTRIBUTION_REQUIRED",
        "Province creation requires explicit compatible state, region, data, port, network, adjacency, position, and locator policies",
    ))
}

/// `patchDefinitions` for one appended row.
fn append_definition(index: &MapIndex, definition: &ProvinceDefinition) -> Result<(String, Vec<u8>), MapError> {
    let file = index
        .definition_file
        .map(|at| index.file(at))
        .ok_or_else(|| MapError::plain("MAP_DEFINITION_FILE_MISSING", "Cannot edit provinces without definition.csv"))?;
    let table = crate::write::source::TableSource::of(file)?;
    let row = [
        definition.id.to_string(),
        definition.color.r.to_string(),
        definition.color.g.to_string(),
        definition.color.b.to_string(),
        definition.kind.clone(),
        definition.coastal.to_string(),
        definition.terrain.clone(),
        definition.continent.to_string(),
    ]
    .join(";");
    Ok((file.relative_path.clone(), super::tables::append_line(&table, &row)?))
}

/// `applySplitProvince`.
pub fn apply_split_province(base: &MapIndex, changes: &mut Changes, allocations: &mut Vec<Value>, op: &Op) -> Result<Option<ChangedBounds>, MapError> {
    let index = current_index(base, changes)?;
    let source_id = op.raw["sourceProvinceId"].as_i64().unwrap_or(-1);
    let (Some(source), Some(bitmap)) = (index.definition(source_id), index.province_bitmap.as_ref().filter(|b| b.bits_per_pixel == 24)) else {
        return Err(MapError::plain("MAP_PROVINCE_SOURCE_INVALID", "Province split requires an existing province and 24-bit provinces.bmp"));
    };
    require_policy(op, source)?;
    let pixels = selected_pixels(&index, source.id, &op.raw["geometry"])?;
    let total = index.raster.as_ref().and_then(|r| r.geometry(source.id)).map_or(0, |g| g.count);
    if pixels.is_empty() || pixels.len() as u64 >= total {
        return Err(MapError::plain("MAP_PROVINCE_SPLIT_GEOMETRY_INVALID", "Split geometry must select some but not all source pixels"));
    }
    let (id, color, evidence) = allocate_province(&index, op.raw["provinceId"].as_i64())?;
    // The row is appended after the last one; its line number is the source table's next.
    let line = index.definitions.iter().map(|d| d.line).max().unwrap_or(0) + 1;
    let definition = definition_from(source, &op.raw, id, color, line);
    if definition.color.packed() == 0 {
        return Err(MapError::plain("MAP_PROVINCE_COLOR_INVALID", "Black cannot be allocated to a province"));
    }
    let existing = index.definitions_across_roots.iter().find(|d| d.color == definition.color);
    let unknown = index.raster.as_ref().is_some_and(|r| r.inner.unknown_colors.iter().any(|c| c.rgb == definition.color.packed()));
    if existing.is_some() || unknown {
        let code = if existing.is_some() && index.definition_by_color(definition.color.packed()).is_none() {
            "MAP_DEPENDENCY_PROVINCE_COLOR_CONFLICT"
        } else {
            "MAP_PROVINCE_COLOR_DUPLICATE"
        };
        let details = existing.map_or_else(|| json!({}), |d| json!({ "source": index.documents[d.document].path }));
        return Err(MapError::new(code, format!("Province color {} is already used", definition.color.key()), details));
    }
    for entry in &evidence {
        let mut value = serde_json::to_value(entry).unwrap_or(Value::Null);
        if value["kind"] == "province-color" {
            value["allocated"] = json!(definition.color.key());
        }
        allocations.push(value);
    }
    let next = bitmap.with_rgb_changes(pixels.iter().map(|&offset| (offset, definition.color)))?;
    let file =
        index.province_bitmap_file.map(|at| index.file(at)).ok_or_else(|| MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province bitmap file is missing"))?;
    changes.add(&file.relative_path, Some(next.encode()?), &op.id, "image/bmp");
    let (path, bytes) = append_definition(&index, &definition)?;
    changes.add_text(&path, bytes, &op.id);
    if source.kind == "land" {
        let states = index.states_of(source.id);
        if states.len() > 1 {
            return Err(MapError::plain("MAP_STATE_MEMBERSHIP_AMBIGUOUS", format!("Province {} belongs to multiple states", source.id)));
        }
        let Some(state) = states.first().map(|&at| &index.states[at]) else {
            return Err(MapError::plain("MAP_STATE_MEMBERSHIP_MISSING", format!("Land province {} has no state", source.id)));
        };
        let mut data = clone_state(state);
        data.provinces.push(definition.id);
        data.provinces = unique_sorted(&data.provinces);
        commit_state(&index, changes, state, &data, PatchFields { provinces: true, ..PatchFields::default() }, &op.id, None, false)?;
    }
    let region_id = region_membership_id(&index, source.id)?;
    let Some(region) = index.region(region_id) else {
        return Err(MapError::plain("MAP_REGION_NOT_FOUND", format!("Strategic region {region_id} does not exist")));
    };
    let mut provinces = region.provinces.clone();
    provinces.push(definition.id);
    commit_region(&index, changes, region, &unique_sorted(&provinces), &op.id)?;
    let Some([min_x, min_y, max_x, max_y, count]) = bitmap.diff_bounds(&next)? else {
        return Err(MapError::plain("MAP_PROVINCE_SPLIT_NO_CHANGE", "Province split did not change any bitmap pixel"));
    };
    Ok(Some(ChangedBounds { min_x: i64::from(min_x), min_y: i64::from(min_y), max_x: i64::from(max_x), max_y: i64::from(max_y), count: u64::from(count) }))
}
