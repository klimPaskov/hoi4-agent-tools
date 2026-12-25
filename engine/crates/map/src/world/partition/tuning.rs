//! Ported from `src/hoi4_agent_tools/map/partition-tuning.ts` (packet at5-map-world).
//!
//! Size bands and strengths of the feature-aware partition (ADR 0058). Every value of the request
//! is optional; the defaults follow the base land and sea province areas of the request, so a
//! request that only sets `landProvincePixels` and `seaProvincePixels` still gets a sensible
//! spread.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::MapError;
use crate::parse::text::{js_number, json_number};
use crate::relief::math::js_round;

/// `Math.max(a, b)`: NaN wins, and `+0` is above `-0`.
pub(crate) fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `Math.min(a, b)`: NaN wins, and `-0` is below `+0`.
pub(crate) fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_positive() { b } else { a }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `PartitionTuning.landArea`: typical land province area in pixels by character of the ground.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LandAreaTuning {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fertile: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hills: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mountain: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waste: Option<f64>,
}

/// `PartitionTuning.seaArea`: sea province area in pixels near a coast and on the open sea.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeaAreaTuning {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coastal: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<f64>,
}

/// Size bands and strengths of the feature-aware partition (ADR 0058). Every value is optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionTuning {
    /// Typical land province area in pixels by character of the ground.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_area: Option<LandAreaTuning>,
    /// Sea province area in pixels near a coast and on the open sea.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sea_area: Option<SeaAreaTuning>,
    /// Lake province area in pixels; a lake no larger than this stays one province.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lake_area: Option<f64>,
    /// `[smallest, largest]` land provinces in a state; the preferred size is their geometric mean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provinces_per_state: Option<[f64; 2]>,
    /// `[smallest, largest]` land provinces in a strategic region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_size: Option<[f64; 2]>,
    /// How strongly a province border is pulled onto a natural line: 0 (not at all) to 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barrier_strength: Option<f64>,
    /// No province is planned smaller than this many pixels. The engine's own floor is 8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_province_pixels: Option<f64>,
    /// A sea channel at most this wide (in pixels) gets two sea provinces across it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrow_strait_px: Option<f64>,
    /// `[row, factor]` points, row 0 at the top edge and 1 at the bottom: the typical land
    /// province area at a row is multiplied by the factor, linearly between points and held
    /// beyond the ends. States keep their province counts, so they grow by the same factor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_by_row: Option<Vec<[f64; 2]>>,
}

/// The land bands of a resolved tuning (`ResolvedPartitionTuning.landArea`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLandArea {
    pub fertile: f64,
    pub plains: f64,
    pub hills: f64,
    pub mountain: f64,
    pub waste: f64,
}

/// The sea bands of a resolved tuning (`ResolvedPartitionTuning.seaArea`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSeaArea {
    pub coastal: f64,
    pub open: f64,
}

/// `{ min, target, max }` group sizes of states and regions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SizeGroup {
    pub min: f64,
    pub target: f64,
    pub max: f64,
}

/// The tuning after defaults and checks (`ResolvedPartitionTuning`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPartitionTuning {
    pub land_area: ResolvedLandArea,
    pub sea_area: ResolvedSeaArea,
    pub lake_area: f64,
    pub states: SizeGroup,
    pub regions: SizeGroup,
    pub sea_regions: SizeGroup,
    pub barrier_strength: f64,
    pub min_province_pixels: f64,
    pub narrow_strait_px: f64,
    /// Largest area any province may be planned at; keeps provinces inside an eighth of the map.
    pub max_province_pixels: f64,
    /// The `areaByRow` points in row order, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_by_row: Option<Vec<[f64; 2]>>,
    /// When the land (or sea) bands were derived from the request's base area rather than given,
    /// the plan is scaled so the mean planned area equals that base area: the request still means
    /// "about this many pixels per province".
    pub normalize_land: bool,
    pub normalize_sea: bool,
    pub land_base: f64,
    pub sea_base: f64,
}

/// The base sizes of a request without the map size (`Omit<PartitionBase, 'width' | 'height'>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionBaseSizes {
    pub land_province_pixels: f64,
    pub sea_province_pixels: f64,
    pub provinces_per_state: f64,
    pub land_provinces_per_region: f64,
    pub sea_provinces_per_region: f64,
}

impl PartitionBaseSizes {
    /// The sizes with the map's dimensions: a `PartitionBase`.
    pub fn with_size(self, width: usize, height: usize) -> PartitionBase {
        PartitionBase {
            width,
            height,
            land_province_pixels: self.land_province_pixels,
            sea_province_pixels: self.sea_province_pixels,
            provinces_per_state: self.provinces_per_state,
            land_provinces_per_region: self.land_provinces_per_region,
            sea_provinces_per_region: self.sea_provinces_per_region,
        }
    }
}

/// What a request fixes before the tuning: the map size and the base province areas and counts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionBase {
    pub width: usize,
    pub height: usize,
    pub land_province_pixels: f64,
    pub sea_province_pixels: f64,
    pub provinces_per_state: f64,
    pub land_provinces_per_region: f64,
    pub sea_provinces_per_region: f64,
}

/// `PARTITION_DEFAULTS`: defaults relative to the base land area, from the vanilla spread
/// (median 160, p10 77, p90 846).
#[derive(Debug, Clone, Copy)]
pub struct PartitionDefaults {
    pub fertile: f64,
    pub hills: f64,
    pub mountain: f64,
    pub waste: f64,
    pub sea_coastal: f64,
    pub sea_open: f64,
    pub lake: f64,
    pub barrier_strength: f64,
    pub min_province_pixels: f64,
    pub narrow_strait_px: f64,
}

/// The defaults of `resolve_partition_tuning` (`PARTITION_DEFAULTS` of the TS).
pub const PARTITION_DEFAULTS: PartitionDefaults = PartitionDefaults {
    fertile: 0.35,
    hills: 1.0,
    mountain: 2.2,
    waste: 3.4,
    sea_coastal: 0.5,
    sea_open: 2.4,
    lake: 6_000.0,
    barrier_strength: 20.0,
    min_province_pixels: 40.0,
    narrow_strait_px: 24.0,
};

/// The smallest and largest `areaByRow` factor.
pub const AREA_BY_ROW_FACTOR: [f64; 2] = [0.25, 8.0];

/// The `areaByRow` factor of a pixel row: linear between the points, held beyond the ends, 1
/// without points.
pub fn area_row_factor(points: Option<&[[f64; 2]]>, y: f64, height: f64) -> f64 {
    let Some(points) = points else { return 1.0 };
    if points.is_empty() {
        return 1.0;
    }
    let row = (y + 0.5) / height;
    if row <= points[0][0] {
        return points[0][1];
    }
    for index in 1..points.len() {
        let [r1, f1] = points[index];
        if row <= r1 {
            let [r0, f0] = points[index - 1];
            return f0 + ((f1 - f0) * (row - r0)) / (r1 - r0);
        }
    }
    points[points.len() - 1][1]
}

/// The province count above which the wiki and the text-table limit advise against a map.
pub const PARTITION_PROVINCE_WARNING: usize = 14_000;
/// The province count above which the text tables stop loading.
pub const PARTITION_PROVINCE_ERROR: usize = 21_000;

fn refuse(code: &str, message: impl Into<String>, details: Value) -> MapError {
    MapError::new(code, message, details)
}

fn check_pixels(name: &str, value: Option<f64>, minimum: f64) -> Result<(), MapError> {
    let Some(value) = value else { return Ok(()) };
    if !value.is_finite() || value < minimum {
        return Err(refuse(
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY",
            format!("partition {name} must be a finite number of at least {} pixels", js_number(minimum)),
            json!({ "field": name, "value": json_number(value), "minimum": json_number(minimum) }),
        ));
    }
    Ok(())
}

fn numbers(values: &[f64]) -> Value {
    Value::Array(values.iter().map(|value| json_number(*value)).collect())
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// One `group` of the TS: the range's geometric mean, or the share of the base target.
fn group(range: Option<[f64; 2]>, target: f64, low: f64, high: f64) -> SizeGroup {
    if let Some(range) = range {
        return SizeGroup { min: range[0], target: js_max(range[0], js_min(range[1], js_round((range[0] * range[1]).sqrt()))), max: range[1] };
    }
    SizeGroup { min: js_max(1.0, js_round(target * low)), target, max: js_max(target, js_round(target * high)) + if target > 1.0 { 1.0 } else { 0.0 } }
}

/// Resolve and check the tuning against the request. Contradictory size bands, a map too small
/// for the minimum province, or an ordering that cannot be met are refused before any pixel is
/// touched, with `MAP_PARTITION_*` codes.
pub fn resolve_partition_tuning(tuning: Option<&PartitionTuning>, base: &PartitionBase) -> Result<ResolvedPartitionTuning, MapError> {
    let min_province_pixels = tuning.and_then(|t| t.min_province_pixels).unwrap_or(PARTITION_DEFAULTS.min_province_pixels);
    check_pixels("minProvincePixels", Some(min_province_pixels), 20.0)?;
    let cell = (base.width.min(base.height) / 14) as f64;
    let cell_limit = cell * cell;
    if min_province_pixels > cell_limit {
        return Err(refuse(
            "MAP_PARTITION_MAP_TOO_SMALL",
            format!(
                "The map is too small for provinces of at least {} pixels: a province may span at most an eighth of the map, about {} pixels here",
                js_number(min_province_pixels),
                js_number(cell_limit)
            ),
            json!({
                "minProvincePixels": json_number(min_province_pixels),
                "maximum": json_number(cell_limit),
                "width": base.width,
                "height": base.height,
            }),
        ));
    }
    let clamp = |value: f64| js_max(min_province_pixels, js_min(cell_limit, js_round(value)));
    let land = base.land_province_pixels;
    let bands = tuning.and_then(|t| t.land_area);
    if let Some(bands) = bands {
        // `Object.entries` of the schema-parsed object: the schema's key order.
        check_pixels("landArea.fertile", bands.fertile, min_province_pixels)?;
        check_pixels("landArea.hills", bands.hills, min_province_pixels)?;
        check_pixels("landArea.mountain", bands.mountain, min_province_pixels)?;
        check_pixels("landArea.waste", bands.waste, min_province_pixels)?;
    }
    let fertile = clamp(bands.and_then(|b| b.fertile).unwrap_or(land * PARTITION_DEFAULTS.fertile));
    let hills = clamp(bands.and_then(|b| b.hills).unwrap_or(land * PARTITION_DEFAULTS.hills));
    let mountain = clamp(bands.and_then(|b| b.mountain).unwrap_or(land * PARTITION_DEFAULTS.mountain));
    let waste = clamp(bands.and_then(|b| b.waste).unwrap_or(land * PARTITION_DEFAULTS.waste));
    if fertile > hills || hills > mountain {
        return Err(refuse(
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY",
            "partition landArea must grow from fertile to hills to mountain (fertile <= hills <= mountain)",
            json!({
                "fertile": json_number(fertile),
                "hills": json_number(hills),
                "mountain": json_number(mountain),
                "waste": json_number(waste),
            }),
        ));
    }
    let sea = tuning.and_then(|t| t.sea_area);
    if let Some(sea) = sea {
        check_pixels("seaArea.coastal", sea.coastal, min_province_pixels)?;
        check_pixels("seaArea.open", sea.open, min_province_pixels)?;
    }
    check_pixels("lakeArea", tuning.and_then(|t| t.lake_area), min_province_pixels)?;
    let coastal = clamp(sea.and_then(|s| s.coastal).unwrap_or(base.sea_province_pixels * PARTITION_DEFAULTS.sea_coastal));
    let open = clamp(sea.and_then(|s| s.open).unwrap_or(base.sea_province_pixels * PARTITION_DEFAULTS.sea_open));
    if coastal > open {
        return Err(refuse(
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY",
            "partition seaArea.coastal may not exceed seaArea.open",
            json!({ "coastal": json_number(coastal), "open": json_number(open) }),
        ));
    }
    let per_state = tuning.and_then(|t| t.provinces_per_state);
    if let Some(per_state) = per_state
        && per_state[0] > per_state[1]
    {
        return Err(refuse(
            "MAP_PARTITION_STATE_SIZE_CONTRADICTORY",
            "partition provincesPerState must be [smallest, largest] with smallest <= largest",
            json!({ "provincesPerState": numbers(&per_state) }),
        ));
    }
    let region_size = tuning.and_then(|t| t.region_size);
    if let Some(region_size) = region_size
        && region_size[0] > region_size[1]
    {
        return Err(refuse(
            "MAP_PARTITION_REGION_SIZE_CONTRADICTORY",
            "partition regionSize must be [smallest, largest] with smallest <= largest",
            json!({ "regionSize": numbers(&region_size) }),
        ));
    }
    let strength = tuning.and_then(|t| t.barrier_strength).unwrap_or(PARTITION_DEFAULTS.barrier_strength);
    if !strength.is_finite() || !(0.0..=60.0).contains(&strength) {
        return Err(refuse(
            "MAP_PARTITION_STRENGTH_INVALID",
            "partition barrierStrength must be from 0 to 60",
            json!({ "barrierStrength": json_number(strength) }),
        ));
    }
    let area_by_row = tuning.and_then(|t| t.area_by_row.as_ref());
    if let Some(points) = area_by_row {
        let valid = !points.is_empty()
            && points.iter().enumerate().all(|(index, [row, factor])| {
                row.is_finite()
                    && *row >= 0.0
                    && *row <= 1.0
                    && factor.is_finite()
                    && *factor >= AREA_BY_ROW_FACTOR[0]
                    && *factor <= AREA_BY_ROW_FACTOR[1]
                    && (index == 0 || *row > points[index - 1][0])
            });
        if !valid {
            return Err(refuse(
                "MAP_PARTITION_AREA_BY_ROW_INVALID",
                format!(
                    "partition areaByRow must be [row, factor] points with rows from 0 to 1 in increasing order and factors from {} to {}",
                    js_number(AREA_BY_ROW_FACTOR[0]),
                    js_number(AREA_BY_ROW_FACTOR[1])
                ),
                json!({ "areaByRow": Value::Array(points.iter().map(|point| numbers(point)).collect()) }),
            ));
        }
    }
    let strait = tuning.and_then(|t| t.narrow_strait_px).unwrap_or(PARTITION_DEFAULTS.narrow_strait_px);
    if !is_integer(strait) || !(4.0..=64.0).contains(&strait) {
        return Err(refuse(
            "MAP_PARTITION_STRENGTH_INVALID",
            "partition narrowStraitPx must be from 4 to 64",
            json!({ "narrowStraitPx": json_number(strait) }),
        ));
    }
    Ok(ResolvedPartitionTuning {
        land_area: ResolvedLandArea { fertile, plains: clamp((fertile * hills).sqrt()), hills, mountain, waste },
        sea_area: ResolvedSeaArea { coastal, open },
        lake_area: clamp(tuning.and_then(|t| t.lake_area).unwrap_or(PARTITION_DEFAULTS.lake)),
        states: group(per_state, base.provinces_per_state, 0.5, 1.6),
        regions: group(region_size, base.land_provinces_per_region, 0.6, 1.5),
        sea_regions: group(None, base.sea_provinces_per_region, 0.5, 1.6),
        barrier_strength: strength,
        min_province_pixels,
        narrow_strait_px: strait,
        max_province_pixels: cell_limit,
        area_by_row: area_by_row.cloned(),
        normalize_land: bands.is_none_or(|b| b.fertile.is_none() && b.hills.is_none() && b.mountain.is_none() && b.waste.is_none()),
        normalize_sea: sea.is_none_or(|s| s.coastal.is_none() && s.open.is_none()),
        land_base: land,
        sea_base: base.sea_province_pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA_BASE: PartitionBase = PartitionBase {
        width: 512,
        height: 256,
        land_province_pixels: 120.0,
        sea_province_pixels: 800.0,
        provinces_per_state: 5.0,
        land_provinces_per_region: 20.0,
        sea_provinces_per_region: 10.0,
    };

    const BASE: PartitionBase = PartitionBase {
        width: 2_048,
        height: 1_024,
        land_province_pixels: 400.0,
        sea_province_pixels: 2_500.0,
        provinces_per_state: 6.0,
        land_provinces_per_region: 25.0,
        sea_provinces_per_region: 10.0,
    };

    /// ZIN's request of 9 November 2026: about three times larger provinces at the top edge.
    const ZIN: [[f64; 2]; 4] = [[0.0, 3.0], [0.3, 1.6], [0.45, 1.0], [1.0, 1.0]];

    fn code_of(result: Result<ResolvedPartitionTuning, MapError>) -> String {
        result.expect_err("expected a refusal").code
    }

    fn close(actual: f64, expected: f64, digits: i32) {
        assert!((actual - expected).abs() < 0.5 * 10f64.powi(-digits), "{actual} is not close to {expected}");
    }

    #[test]
    fn area_by_row_interpolates_between_its_points_and_holds_beyond_the_ends() {
        assert_eq!(area_row_factor(None, 10.0, 100.0), 1.0);
        close(area_row_factor(Some(&ZIN), 0.0, 1000.0), 2.999, 2);
        close(area_row_factor(Some(&ZIN), 150.0 - 0.5, 1000.0), 2.3, 5);
        close(area_row_factor(Some(&ZIN), 375.0 - 0.5, 1000.0), 1.3, 5);
        assert_eq!(area_row_factor(Some(&ZIN), 800.0, 1000.0), 1.0);
        assert_eq!(area_row_factor(Some(&[[0.5, 2.0]]), 0.0, 100.0), 2.0);
        assert_eq!(area_row_factor(Some(&[[0.5, 2.0]]), 99.0, 100.0), 2.0);
        assert_eq!(area_row_factor(Some(&[]), 5.0, 100.0), 1.0);
    }

    #[test]
    fn area_by_row_refuses_rows_out_of_order_or_range_and_factors_out_of_range() {
        let invalid: [Vec<[f64; 2]>; 6] =
            [vec![], vec![[0.5, 2.0], [0.4, 1.0]], vec![[0.5, 2.0], [0.5, 1.0]], vec![[1.2, 2.0]], vec![[0.5, 0.1]], vec![[0.5, 9.0]]];
        for area_by_row in invalid {
            let tuning = PartitionTuning { area_by_row: Some(area_by_row.clone()), ..Default::default() };
            assert_eq!(code_of(resolve_partition_tuning(Some(&tuning), &AREA_BASE)), "MAP_PARTITION_AREA_BY_ROW_INVALID", "{area_by_row:?}");
        }
        let tuning = PartitionTuning { area_by_row: Some(ZIN.to_vec()), ..Default::default() };
        assert_eq!(resolve_partition_tuning(Some(&tuning), &AREA_BASE).unwrap().area_by_row, Some(ZIN.to_vec()));
        assert_eq!(resolve_partition_tuning(Some(&PartitionTuning::default()), &AREA_BASE).unwrap().area_by_row, None);
    }

    #[test]
    fn derives_the_bands_from_the_request_and_keeps_them_ordered() {
        let tuning = resolve_partition_tuning(None, &BASE).unwrap();
        assert_eq!(tuning.land_area.fertile, js_round(400.0 * PARTITION_DEFAULTS.fertile));
        assert!(tuning.land_area.fertile <= tuning.land_area.plains);
        assert!(tuning.land_area.plains <= tuning.land_area.hills);
        assert!(tuning.land_area.hills <= tuning.land_area.mountain);
        assert!(tuning.sea_area.coastal < tuning.sea_area.open);
        assert_eq!(tuning.states, SizeGroup { min: 3.0, target: 6.0, max: 11.0 });
        assert_eq!(tuning.regions.target, 25.0);
        assert!(tuning.normalize_land);
        assert!(tuning.normalize_sea);
        // Provinces stay inside an eighth of the map.
        assert_eq!(tuning.max_province_pixels, 73.0 * 73.0);
    }

    #[test]
    fn takes_explicit_bands_as_written_without_scaling_them() {
        let tuning = PartitionTuning {
            land_area: Some(LandAreaTuning { fertile: Some(90.0), hills: Some(300.0), mountain: Some(700.0), waste: Some(1_000.0) }),
            sea_area: Some(SeaAreaTuning { coastal: Some(800.0), open: Some(5_000.0) }),
            provinces_per_state: Some([6.0, 12.0]),
            region_size: Some([20.0, 45.0]),
            barrier_strength: Some(30.0),
            min_province_pixels: Some(50.0),
            narrow_strait_px: Some(16.0),
            ..Default::default()
        };
        let resolved = resolve_partition_tuning(Some(&tuning), &BASE).unwrap();
        assert_eq!(resolved.land_area.fertile, 90.0);
        assert_eq!(resolved.land_area.hills, 300.0);
        assert_eq!(resolved.land_area.mountain, 700.0);
        assert_eq!(resolved.land_area.waste, 1_000.0);
        assert_eq!(resolved.sea_area, ResolvedSeaArea { coastal: 800.0, open: 5_000.0 });
        assert_eq!(resolved.states, SizeGroup { min: 6.0, target: 8.0, max: 12.0 });
        assert_eq!(resolved.regions.min, 20.0);
        assert_eq!(resolved.regions.max, 45.0);
        assert!(!resolved.normalize_land);
        assert!(!resolved.normalize_sea);
        assert_eq!(resolved.barrier_strength, 30.0);
        assert_eq!(resolved.narrow_strait_px, 16.0);
    }

    #[test]
    fn takes_the_lake_province_area_capped_at_the_largest_province_the_map_allows() {
        let lake = |tuning: PartitionTuning, base: &PartitionBase| resolve_partition_tuning(Some(&tuning), base);
        assert_eq!(resolve_partition_tuning(None, &BASE).unwrap().lake_area, PARTITION_DEFAULTS.lake.min(73.0 * 73.0));
        assert_eq!(lake(PartitionTuning { lake_area: Some(3_000.0), ..Default::default() }, &BASE).unwrap().lake_area, 3_000.0);
        assert_eq!(lake(PartitionTuning { lake_area: Some(14_000.0), ..Default::default() }, &BASE).unwrap().lake_area, 73.0 * 73.0);
        let wide = PartitionBase { width: 5_632, height: 2_048, ..BASE };
        assert_eq!(lake(PartitionTuning { lake_area: Some(14_000.0), ..Default::default() }, &wide).unwrap().lake_area, 14_000.0);
        let contradictory = PartitionTuning { lake_area: Some(50.0), min_province_pixels: Some(60.0), ..Default::default() };
        assert_eq!(code_of(lake(contradictory, &BASE)), "MAP_PARTITION_AREA_BANDS_CONTRADICTORY");
    }

    #[test]
    fn refuses_contradictory_size_bands_a_map_too_small_for_the_minimum_and_bad_strengths() {
        let refuse = |tuning: PartitionTuning, base: &PartitionBase| code_of(resolve_partition_tuning(Some(&tuning), base));
        let land = |fertile, hills, mountain| LandAreaTuning { fertile, hills, mountain, waste: None };
        assert_eq!(
            refuse(PartitionTuning { land_area: Some(land(Some(900.0), Some(300.0), None)), ..Default::default() }, &BASE),
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY"
        );
        assert_eq!(
            refuse(PartitionTuning { land_area: Some(land(None, Some(500.0), Some(400.0))), ..Default::default() }, &BASE),
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY"
        );
        assert_eq!(
            refuse(PartitionTuning { land_area: Some(land(Some(30.0), None, None)), min_province_pixels: Some(60.0), ..Default::default() }, &BASE),
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY"
        );
        assert_eq!(
            refuse(PartitionTuning { sea_area: Some(SeaAreaTuning { coastal: Some(5_000.0), open: Some(1_000.0) }), ..Default::default() }, &BASE),
            "MAP_PARTITION_AREA_BANDS_CONTRADICTORY"
        );
        assert_eq!(refuse(PartitionTuning { provinces_per_state: Some([9.0, 3.0]), ..Default::default() }, &BASE), "MAP_PARTITION_STATE_SIZE_CONTRADICTORY");
        assert_eq!(refuse(PartitionTuning { region_size: Some([40.0, 10.0]), ..Default::default() }, &BASE), "MAP_PARTITION_REGION_SIZE_CONTRADICTORY");
        let small = PartitionBase { width: 256, height: 256, ..BASE };
        assert_eq!(refuse(PartitionTuning { min_province_pixels: Some(400.0), ..Default::default() }, &small), "MAP_PARTITION_MAP_TOO_SMALL");
        assert_eq!(refuse(PartitionTuning { barrier_strength: Some(90.0), ..Default::default() }, &BASE), "MAP_PARTITION_STRENGTH_INVALID");
        assert_eq!(refuse(PartitionTuning { narrow_strait_px: Some(2.0), ..Default::default() }, &BASE), "MAP_PARTITION_STRENGTH_INVALID");
    }

    #[test]
    fn a_refusal_carries_the_ts_message_and_details() {
        let tuning = PartitionTuning { min_province_pixels: Some(400.0), ..Default::default() };
        let error = resolve_partition_tuning(Some(&tuning), &PartitionBase { width: 256, height: 256, ..BASE }).unwrap_err();
        assert_eq!(
            error.message,
            "The map is too small for provinces of at least 400 pixels: a province may span at most an eighth of the map, about 324 pixels here"
        );
        assert_eq!(error.details, json!({ "minProvincePixels": 400, "maximum": 324, "width": 256, "height": 256 }));
        let tuning = PartitionTuning { land_area: Some(LandAreaTuning { hills: Some(10.0), ..Default::default() }), ..Default::default() };
        let error = resolve_partition_tuning(Some(&tuning), &BASE).unwrap_err();
        assert_eq!(error.message, "partition landArea.hills must be a finite number of at least 40 pixels");
        assert_eq!(error.details, json!({ "field": "landArea.hills", "value": 10, "minimum": 40 }));
    }
}
