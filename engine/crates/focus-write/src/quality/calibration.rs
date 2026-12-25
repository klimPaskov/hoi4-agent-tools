//! The metric table, the calibration data of the vanilla focus trees and the soft-metric verdict
//! rules. Ported from `quality/calibration.ts` and `quality/stored-calibration.ts`.
//!
//! The calibration data is `data/focus-quality-calibration.json`, byte-identical to the file the
//! TypeScript tools read.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::metrics::{CONVERGENCE_MINIMUM_ROWS, MINIMUM_FOCUSES_FOR_SOFT_METRICS};

/// Bumped whenever a metric definition or the way a tree is measured changes.
pub const QUALITY_METRIC_DEFINITIONS_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualityMetricInfo {
    pub id: &'static str,
    /// `H`, `S` or `D`.
    pub group: char,
    pub name: &'static str,
    pub unit: &'static str,
    /// `high`: larger is worse. `low`: smaller is worse (fill ratio).
    pub high_is_worse: bool,
    /// Limits come from vanilla statistics.
    pub calibrated: bool,
    /// Connector metrics are computed under the orthogonal model and skip trees with unresolved offsets.
    pub connector_model: bool,
}

const fn info(
    id: &'static str,
    group: char,
    name: &'static str,
    unit: &'static str,
    high_is_worse: bool,
    calibrated: bool,
    connector_model: bool,
) -> QualityMetricInfo {
    QualityMetricInfo { id, group, name, unit, high_is_worse, calibrated, connector_model }
}

/// Everything the rubric measures, in scorecard order.
pub const QUALITY_METRICS: [QualityMetricInfo; 20] = [
    info("H1", 'H', "duplicate coordinates", "focuses", true, false, false),
    info("H2", 'H', "prerequisite not above", "links", true, false, false),
    info("H3", 'H', "overlapping plaques", "pairs", true, false, false),
    info("H4", 'H', "connector through a plaque", "per 100 links", true, true, true),
    info("H5", 'H', "crossing connectors", "per 100 links", true, true, true),
    info("S1", 'S', "largest empty rectangle", "fraction of the canvas", true, true, false),
    info("S2", 'S', "side balance", "fraction", true, true, false),
    info("S3", 'S', "mass skew", "fraction of half width", true, true, false),
    info("S4", 'S', "fill ratio", "fraction", false, true, false),
    info("S5", 'S', "row-centroid wander", "fraction of width", true, true, false),
    info("S6", 'S', "sideways jogs in single-focus chains", "per 100 links", true, true, false),
    info("S7", 'S', "interleaved sibling subtrees", "fraction of pairs", true, true, false),
    info("S8", 'S', "fan-out off its parent", "columns", true, false, false),
    info("S9", 'S', "merged connector bars", "per 100 links", true, true, true),
    info("S10", 'S', "vertical slack", "rows", true, true, false),
    info("S11", 'S', "sibling cohorts on mixed rows", "fraction of cohorts", true, true, false),
    info("D1", 'D', "longest single-successor chain", "focuses", true, true, false),
    info("D2", 'D', "leaf fraction", "fraction", true, true, false),
    info("D3", 'D', "exclusive choices that fully reconverge", "sets", true, false, false),
    info("D4", 'D', "tall narrow canvas", "rows per plaque column", true, false, false),
];

pub fn quality_metric_info(id: &str) -> Option<&'static QualityMetricInfo> {
    QUALITY_METRICS.iter().find(|metric| metric.id == id)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricLimits {
    /// `high` or `low`.
    pub direction: String,
    pub review: f64,
    pub revise: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricStatistics {
    pub min: f64,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
    pub max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityVerdictRules {
    /// The revise limit is the vanilla maximum plus this multiple of (maximum minus median).
    pub revise_margin: f64,
    /// This many soft metrics beyond their review limit make the verdict `revise`.
    pub revise_count: usize,
    /// Connector metrics under the unverified orthogonal model can raise a tree to `review` at most.
    pub advisory_metrics: Vec<String>,
    /// D3 only flags choices that rejoin at least this many rows below.
    pub convergence_minimum_rows: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationBucket {
    pub id: String,
    pub minimum_focuses: i64,
    pub maximum_focuses: i64,
    pub tree_count: usize,
    pub statistics: BTreeMap<String, MetricStatistics>,
    pub limits: BTreeMap<String, MetricLimits>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationTree {
    pub id: String,
    pub file: String,
    pub focus_count: usize,
    pub bucket: String,
    pub ambiguous_positions: bool,
    pub values: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationGame {
    pub version_label: String,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationSource {
    pub file: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityCalibration {
    pub schema_version: u32,
    pub metric_definitions_version: u32,
    pub game: CalibrationGame,
    pub generated_by: String,
    pub minimum_focuses_for_soft_metrics: usize,
    pub verdict_rules: QualityVerdictRules,
    pub buckets: Vec<CalibrationBucket>,
    pub score_weights: BTreeMap<String, f64>,
    pub sources: Vec<CalibrationSource>,
    pub trees: Vec<CalibrationTree>,
}

static STORED: OnceLock<QualityCalibration> = OnceLock::new();

/// The statistics of the vanilla focus trees stored with the tool.
pub fn stored_quality_calibration() -> &'static QualityCalibration {
    STORED
        .get_or_init(|| serde_json::from_str(include_str!("../../data/focus-quality-calibration.json")).expect("the stored focus quality calibration is valid"))
}

/// Limits that come from the rubric itself, not from vanilla statistics.
pub fn fixed_quality_limit(id: &str) -> Option<MetricLimits> {
    let limits = |review: f64, revise: f64| Some(MetricLimits { direction: "high".into(), review, revise });
    match id {
        "H1" | "H2" | "H3" | "D3" => limits(0.0, 0.0),
        "S8" => limits(2.0, 3.0),
        "D4" => limits(2.5, 2.5),
        _ => None,
    }
}

pub const QUALITY_BUCKET_BOUNDS: [(&str, i64, i64); 3] = [("small", 0, 39), ("medium", 40, 120), ("large", 121, i64::MAX)];

pub fn bucket_id_for_focus_count(focus_count: usize) -> &'static str {
    let count = focus_count as i64;
    QUALITY_BUCKET_BOUNDS
        .iter()
        .find(|(_, minimum, maximum)| count >= *minimum && count <= *maximum)
        .map(|(id, _, _)| *id)
        .expect("the buckets cover every count")
}

/// Linear interpolation between order statistics (the common "type 7" percentile).
pub fn quantile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let position = (sorted.len() - 1) as f64 * fraction;
    let lower = position.floor();
    let upper = position.ceil();
    sorted[lower as usize] + (sorted[upper as usize] - sorted[lower as usize]) * (position - lower)
}

/// `Number(value.toFixed(4))`: JavaScript rounds an exact tie to the larger neighbour, so ties are
/// resolved here instead of by the formatter's round-half-to-even.
pub fn round_metric(value: f64) -> f64 {
    super::js::to_fixed(value, 4).parse().unwrap_or(value)
}

pub fn metric_statistics(values: &[f64]) -> Option<MetricStatistics> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(MetricStatistics {
        min: round_metric(sorted[0]),
        p10: round_metric(quantile(&sorted, 0.1)),
        p50: round_metric(quantile(&sorted, 0.5)),
        p90: round_metric(quantile(&sorted, 0.9)),
        max: round_metric(sorted[sorted.len() - 1]),
    })
}

/// The verdict rules measured to fit the vanilla corpus.
pub fn default_verdict_rules() -> QualityVerdictRules {
    QualityVerdictRules {
        revise_margin: 1.0,
        revise_count: 5,
        advisory_metrics: vec!["H4".into(), "H5".into(), "S9".into()],
        convergence_minimum_rows: CONVERGENCE_MINIMUM_ROWS,
    }
}

/// Review limit: the edge of the vanilla range. Revise limit: that edge plus a margin of the spread
/// above the median (design proxies flag at the edge itself).
pub fn derive_limits(id: &str, statistics: &MetricStatistics, rules: &QualityVerdictRules) -> Option<MetricLimits> {
    if let Some(fixed) = fixed_quality_limit(id) {
        return Some(fixed);
    }
    let info = quality_metric_info(id)?;
    if !info.calibrated {
        return None;
    }
    if info.group == 'D' {
        return Some(MetricLimits { direction: "high".into(), review: statistics.max, revise: statistics.max });
    }
    let floor = |extreme: f64| 0.02 * extreme.abs().max(1.0);
    Some(if info.high_is_worse {
        MetricLimits {
            direction: "high".into(),
            review: statistics.max,
            revise: round_metric(statistics.max + rules.revise_margin * (statistics.max - statistics.p50).max(floor(statistics.max))),
        }
    } else {
        MetricLimits {
            direction: "low".into(),
            review: statistics.min,
            revise: round_metric(statistics.min - rules.revise_margin * (statistics.p50 - statistics.min).max(floor(statistics.min))),
        }
    })
}

pub fn build_calibration_buckets(trees: &[CalibrationTree], rules: &QualityVerdictRules) -> Vec<CalibrationBucket> {
    QUALITY_BUCKET_BOUNDS
        .iter()
        .map(|(bucket_id, minimum, maximum)| {
            let members: Vec<&CalibrationTree> = trees.iter().filter(|tree| tree.bucket == *bucket_id).collect();
            let mut statistics = BTreeMap::new();
            let mut limits = BTreeMap::new();
            // Trees below 40 focuses are too few in vanilla to calibrate on; they borrow the medium limits.
            if *bucket_id != "small" {
                for metric in QUALITY_METRICS.iter().filter(|m| m.calibrated) {
                    let values: Vec<f64> = members
                        .iter()
                        .filter(|tree| !(metric.connector_model && tree.ambiguous_positions))
                        .filter_map(|tree| tree.values.get(metric.id).copied())
                        .collect();
                    let Some(stats) = metric_statistics(&values) else { continue };
                    if let Some(derived) = derive_limits(metric.id, &stats, rules) {
                        limits.insert(metric.id.to_string(), derived);
                    }
                    statistics.insert(metric.id.to_string(), stats);
                }
            }
            CalibrationBucket {
                id: bucket_id.to_string(),
                minimum_focuses: *minimum,
                maximum_focuses: if *maximum == i64::MAX { 100_000 } else { *maximum },
                tree_count: members.len(),
                statistics,
                limits,
            }
        })
        .collect()
}

/// Weights of the 0 to 100 convenience score; the verdict never depends on them.
pub fn default_score_weights() -> BTreeMap<String, f64> {
    [
        ("H4", 1.0),
        ("H5", 1.0),
        ("S1", 1.5),
        ("S2", 1.5),
        ("S3", 1.5),
        ("S4", 1.0),
        ("S5", 1.0),
        ("S6", 1.0),
        ("S7", 1.0),
        ("S9", 0.5),
        ("S10", 0.5),
        ("S11", 0.5),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), *v))
    .collect()
}

/// The statistics of the bucket a tree of this size is compared with. Trees below 40 focuses are
/// judged against the medium bucket's review limits only.
pub fn calibration_bucket_for(calibration: &QualityCalibration, focus_count: usize) -> &CalibrationBucket {
    let id = bucket_id_for_focus_count(focus_count);
    let lookup = if id == "small" { "medium" } else { id };
    calibration.buckets.iter().find(|bucket| bucket.id == lookup).expect("the calibration holds every bucket")
}

pub fn limits_for(bucket: &CalibrationBucket, id: &str) -> Option<MetricLimits> {
    fixed_quality_limit(id).or_else(|| bucket.limits.get(id).cloned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftMetricStatus {
    Ok,
    Review,
    Revise,
}

/// True when a value lies beyond a limit, in the direction in which the metric gets worse.
pub fn beyond_limit(direction: &str, value: f64, limit: f64) -> bool {
    if direction == "high" { value > limit } else { value < limit }
}

/// Where a calibrated soft metric stands against its limits, compared at the stored precision. A
/// tree below 40 focuses and an advisory metric reach `review` at most.
pub fn soft_metric_status(id: &str, value: f64, limits: &MetricLimits, bucket_id: &str, rules: &QualityVerdictRules) -> SoftMetricStatus {
    let comparable = round_metric(value);
    if beyond_limit(&limits.direction, comparable, limits.revise) {
        return if bucket_id == "small" || rules.advisory_metrics.iter().any(|m| m == id) { SoftMetricStatus::Review } else { SoftMetricStatus::Revise };
    }
    if beyond_limit(&limits.direction, comparable, limits.review) { SoftMetricStatus::Review } else { SoftMetricStatus::Ok }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftVerdict {
    Pass,
    Review,
    Revise,
}

/// The verdict the calibrated soft metrics alone give. Hard defects and design flags are added by
/// the caller.
pub fn soft_verdict(statuses: &[(&str, SoftMetricStatus)], bucket_id: &str, rules: &QualityVerdictRules) -> SoftVerdict {
    let beyond: Vec<&(&str, SoftMetricStatus)> = statuses.iter().filter(|(_, status)| *status != SoftMetricStatus::Ok).collect();
    let counted = beyond.iter().filter(|(id, _)| !rules.advisory_metrics.iter().any(|m| m == id)).count();
    if statuses.iter().any(|(_, status)| *status == SoftMetricStatus::Revise) || (bucket_id != "small" && counted >= rules.revise_count) {
        return SoftVerdict::Revise;
    }
    if beyond.is_empty() { SoftVerdict::Pass } else { SoftVerdict::Review }
}

/// True when a tree is large enough for the vanilla-calibrated soft metrics.
pub fn supports_soft_metrics(focus_count: usize) -> bool {
    focus_count >= MINIMUM_FOCUSES_FOR_SOFT_METRICS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stored_calibration_loads_with_three_buckets() {
        let calibration = stored_quality_calibration();
        assert_eq!(calibration.buckets.len(), 3);
        assert_eq!(calibration.verdict_rules, default_verdict_rules());
        assert_eq!(calibration.trees.len(), 67);
    }

    #[test]
    fn javascript_rounds_an_exact_tie_up() {
        assert_eq!(round_metric(0.03125), 0.0313);
        assert_eq!(round_metric(1.0), 1.0);
        assert_eq!(round_metric(0.30000000000000004), 0.3);
    }

    #[test]
    fn buckets_split_at_forty_and_one_hundred_twenty_one() {
        assert_eq!(bucket_id_for_focus_count(39), "small");
        assert_eq!(bucket_id_for_focus_count(40), "medium");
        assert_eq!(bucket_id_for_focus_count(121), "large");
    }
}
