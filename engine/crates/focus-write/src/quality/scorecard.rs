//! Applies the calibration to a measurement and produces the verdict, the scorecard and the fix
//! hints. Ported from `quality/scorecard.ts`.

use hoi4_core::canonical::compare_code_units;
use serde_json::{Map, Value, json};

use super::branches::{BranchSummary, summarize_branches};
use super::calibration::*;
use super::js::{hypot, json_number, math_round, number_text, to_fixed};
use super::metrics::CONVERGENCE_ROW_WINDOW;
use super::types::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScorecardStatus {
    Ok,
    Review,
    Revise,
    Blocked,
    Flag,
    NotEvaluated,
}

impl ScorecardStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Review => "review",
            Self::Revise => "revise",
            Self::Blocked => "blocked",
            Self::Flag => "flag",
            Self::NotEvaluated => "not_evaluated",
        }
    }

    fn order(self) -> u8 {
        match self {
            Self::Blocked => 0,
            Self::Revise => 1,
            Self::Review => 2,
            Self::Flag => 3,
            Self::Ok => 4,
            Self::NotEvaluated => 5,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScorecardFix {
    pub action: &'static str,
    pub target_focus_ids: Vec<String>,
    pub suggested: String,
    pub expected_metric_change: String,
    /// False for design flags: changing them changes what the player does.
    pub preserves_gameplay: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScorecardRow {
    pub id: &'static str,
    pub name: &'static str,
    pub group: char,
    pub value: f64,
    pub unit: &'static str,
    pub review_limit: Option<f64>,
    pub revise_limit: Option<f64>,
    pub vanilla_median: Option<f64>,
    pub status: ScorecardStatus,
    /// False for rows that are shown but never move the verdict (S8).
    pub in_verdict: bool,
    pub r#where: Vec<String>,
    pub message: String,
    pub fix: Option<ScorecardFix>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityReport {
    /// `blocked`, `revise`, `review` or `pass`.
    pub verdict: &'static str,
    /// Convenience score from 0 to 100 for before and after comparisons; the verdict is authoritative.
    pub score: i64,
    pub summary: String,
    pub focus_count: usize,
    pub bucket: &'static str,
    /// False when the tree is below the size the vanilla calibration covers.
    pub soft_metrics_evaluated: bool,
    pub scorecard: Vec<ScorecardRow>,
    pub next_actions: Vec<String>,
    pub not_evaluated: Vec<String>,
    pub branches: Vec<BranchSummary>,
}

const WHERE_LIMIT: usize = 8;

/// What the tool never judges; echoed in every response so "ok" cannot read as "done".
pub const QUALITY_NOT_EVALUATED: [&str; 3] = [
    "gameplay and balance",
    "visual review: call hoi4.focus_render and look at the image",
    "in-game connector geometry at other UI scales and zoom levels: the orthogonal model is confirmed in game 1.19.4.1 at the default scale and zoom only",
];

fn format_number(value: f64) -> String {
    if value == value.trunc() {
        return number_text(value);
    }
    if value.abs() >= 10.0 { to_fixed(value, 1) } else { to_fixed(value, 2) }
}

fn percent(value: f64) -> String {
    format!("{}%", number_text(math_round(value * 100.0)))
}

fn cap(ids: Vec<String>) -> Vec<String> {
    ids.into_iter().take(WHERE_LIMIT).collect()
}

fn list_ids(ids: &[String], limit: usize) -> String {
    let shown = ids.iter().take(limit).cloned().collect::<Vec<_>>().join(", ");
    if ids.len() > limit { format!("{shown} and {} more", ids.len() - limit) } else { shown }
}

fn plural(count: i64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

struct RowDraft {
    r#where: Vec<String>,
    message: String,
    fix: Option<ScorecardFix>,
}

fn fix(action: &'static str, targets: Vec<String>, suggested: String, change: String, preserves: bool) -> Option<ScorecardFix> {
    Some(ScorecardFix { action, target_focus_ids: targets, suggested, expected_metric_change: change, preserves_gameplay: preserves })
}

fn nearest_branches(branches: &[BranchSummary], centre_x: f64, centre_y: f64, count: usize) -> Vec<&BranchSummary> {
    let mut scored: Vec<(&BranchSummary, f64)> = branches
        .iter()
        .filter(|b| !b.id.is_empty())
        .map(|branch| (branch, hypot(branch.centroid_x - centre_x, (branch.centroid_y - centre_y) * 2.0)))
        .collect();
    scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| compare_code_units(&a.0.id, &b.0.id)));
    scored.into_iter().take(count).map(|(branch, _)| branch).collect()
}

fn flat<T>(items: &[T], each: impl Fn(&T) -> Vec<String>) -> Vec<String> {
    items.iter().flat_map(each).collect()
}

fn draft_for(id: &str, measurement: &QualityMeasurement, graph: &QualityGraph, branches: &[BranchSummary]) -> RowDraft {
    let locators = &measurement.locators;
    let counts = &measurement.counts;
    let value = measurement.values.get(id).copied().unwrap_or(0.0);
    let (width, rows, node_count) = (measurement.width, measurement.rows, measurement.node_count);
    let position = |focus_id: &str| graph.position[focus_id];
    let none = |message: &str| RowDraft { r#where: Vec::new(), message: message.to_string(), fix: None };
    match id {
        "H1" => match locators.duplicate_coordinates.first() {
            None => none("No two focuses share a coordinate"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.duplicate_coordinates, |d| d.focus_ids.clone())),
                message: format!("{} share ({}, {}); give each its own grid cell", list_ids(&first.focus_ids, 4), first.x, first.y),
                fix: fix(
                    "separate_focuses",
                    cap(first.focus_ids.iter().skip(1).cloned().collect()),
                    format!(
                        "Move {} to a free cell on row {}, at least 2 columns from its neighbours",
                        first.focus_ids.get(1).map_or("undefined", String::as_str),
                        first.y
                    ),
                    "H1 reaches 0".into(),
                    true,
                ),
            },
        },
        "H2" => match locators.parent_not_above.first() {
            None => none("Every prerequisite sits above its dependants"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.parent_not_above, |p| vec![p.parent_id.clone(), p.child_id.clone()])),
                message: format!("{} is not above {}; a prerequisite must sit on an earlier row", first.parent_id, first.child_id),
                fix: fix(
                    "move_prerequisite_up",
                    vec![first.child_id.clone()],
                    format!("Move {} to row {} or lower", first.child_id, position(&first.parent_id).1 + 1),
                    "H2 reaches 0".into(),
                    true,
                ),
            },
        },
        "H3" => match locators.overlaps.first() {
            None => none("No two plaques overlap on a row"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.overlaps, |o| vec![o.left_id.clone(), o.right_id.clone()])),
                message: format!(
                    "{} and {} are {} column apart on row {}, but a plaque is about 1.6 columns wide; spread them to 2",
                    first.left_id,
                    first.right_id,
                    format_number(first.distance as f64),
                    first.y
                ),
                fix: fix(
                    "separate_focuses",
                    vec![first.right_id.clone()],
                    format!("Move {} to x={} (or {} to x={})", first.right_id, position(&first.left_id).0 + 2, first.left_id, position(&first.right_id).0 - 2),
                    format!("H3 falls from {} to {} or less", counts.overlaps, 0.max(counts.overlaps - 1)),
                    true,
                ),
            },
        },
        "H4" => match locators.stems_through_plaques.first() {
            None => none("No connector runs through an unrelated plaque"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.stems_through_plaques, |s| vec![s.parent_id.clone(), s.child_id.clone(), s.focus_id.clone()])),
                message: format!(
                    "{} connector stems run through plaques; {} to {} passes {}",
                    counts.stems_through_plaques, first.parent_id, first.child_id, first.focus_id
                ),
                fix: fix(
                    "reroute_connector",
                    vec![first.focus_id.clone()],
                    format!("Move {} out of the column of {}, or move {} closer to {}", first.focus_id, first.parent_id, first.child_id, first.parent_id),
                    "H4 falls toward 0 per 100 links".into(),
                    true,
                ),
            },
        },
        "H5" => match locators.crossings.first() {
            None => none("No unrelated connectors cross"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.crossings, |c| {
                    vec![c.first_parent_id.clone(), c.first_child_id.clone(), c.second_parent_id.clone(), c.second_child_id.clone()]
                })),
                message: format!(
                    "{} unrelated connectors cross; {} to {} crosses {} to {}",
                    counts.crossings, first.first_parent_id, first.first_child_id, first.second_parent_id, first.second_child_id
                ),
                fix: fix(
                    "reroute_connector",
                    vec![first.first_child_id.clone(), first.second_child_id.clone()],
                    format!(
                        "Swap the columns of {} and {}, or move one of them to the other side of {}",
                        first.first_child_id, first.second_child_id, first.first_parent_id
                    ),
                    "H5 falls toward 0 per 100 links".into(),
                    true,
                ),
            },
        },
        "S1" => {
            let Some(region) = locators.empty_rectangle else { return none("No empty area") };
            let near = nearest_branches(branches, (region.minimum_x + region.maximum_x) as f64 / 2.0, (region.minimum_y + region.maximum_y) as f64 / 2.0, 2);
            let near_ids: Vec<String> = near.iter().map(|b| b.id.clone()).collect();
            RowDraft {
                r#where: cap(near_ids.clone()),
                message: format!(
                    "A {} by {} cell area ({} of the canvas) is empty at columns {} to {}, rows {} to {}{}",
                    region.maximum_x - region.minimum_x + 1,
                    region.maximum_y - region.minimum_y + 1,
                    percent(value),
                    region.minimum_x,
                    region.maximum_x,
                    region.minimum_y,
                    region.maximum_y,
                    if near.is_empty() { String::new() } else { format!("; nearest branches: {}", near_ids.join(", ")) }
                ),
                fix: fix(
                    "fill_empty_area",
                    cap(near_ids),
                    "Lengthen the short branch, move it under the heavier branch, or recentre the trunk on the heavier subtree; this is a design call".into(),
                    format!("S1 falls from {} toward the vanilla median", format_number(value)),
                    true,
                ),
            }
        }
        "S2" | "S3" => {
            let heavy_side = if locators.sides.left >= locators.sides.right { "left" } else { "right" };
            let mut candidates: Vec<&BranchSummary> = branches
                .iter()
                .filter(|b| !b.id.is_empty() && if heavy_side == "left" { b.centroid_x < locators.sides.centre } else { b.centroid_x > locators.sides.centre })
                .collect();
            candidates.sort_by(|a, b| b.focus_count.cmp(&a.focus_count).then_with(|| compare_code_units(&a.id, &b.id)));
            let heavy = candidates.first();
            RowDraft {
                r#where: heavy.map(|h| vec![h.id.clone()]).unwrap_or_default(),
                message: if id == "S2" {
                    format!(
                        "{} focuses sit left of column {} and {} right of it",
                        locators.sides.left,
                        format_number(locators.sides.centre),
                        locators.sides.right
                    )
                } else {
                    format!("The focus mass sits {}% of the half width off the canvas centre", format_number(value * 100.0))
                },
                fix: fix(
                    "rebalance_branches",
                    heavy.map(|h| vec![h.id.clone()]).unwrap_or_default(),
                    format!(
                        "Recentre the trunk on the {heavy_side} side{}, or move a branch to the lighter side",
                        heavy.map_or(String::new(), |h| format!(" (largest branch: {}, {} focuses)", h.id, h.focus_count))
                    ),
                    format!("{id} falls from {} toward the vanilla median", format_number(value)),
                    true,
                ),
            }
        }
        "S4" => RowDraft {
            r#where: Vec::new(),
            message: format!("{} focuses cover {} columns by {} rows, a fill of {}", node_count, width + 1, rows, format_number(value)),
            fix: fix(
                "tighten_layout",
                Vec::new(),
                "Pull lanes closer together and close empty rows with focus_rewrite layoutMode compact".into(),
                format!("S4 rises from {} toward the vanilla median", format_number(value)),
                true,
            ),
        },
        "S5" => {
            let message = match locators.row_centroids {
                None => "Row centres stay aligned".to_string(),
                Some(c) => format!(
                    "Row centres wander {} columns: row {} is centred at x={} and row {} at x={}",
                    format_number(c.maximum_mean - c.minimum_mean),
                    c.minimum_row,
                    format_number(c.minimum_mean),
                    c.maximum_row,
                    format_number(c.maximum_mean)
                ),
            };
            RowDraft {
                r#where: Vec::new(),
                message,
                fix: fix(
                    "straighten_trunk",
                    Vec::new(),
                    "Straighten the trunk so each generation stays under its parent instead of stepping sideways".into(),
                    format!("S5 falls from {} toward the vanilla median", format_number(value)),
                    true,
                ),
            }
        }
        "S6" => match locators.detours.first() {
            None => none("Single-focus chains run straight down"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.detours, |d| vec![d.parent_id.clone(), d.child_id.clone()])),
                message: format!(
                    "{} single-focus links jog sideways; {} to {} is {} column{} off",
                    counts.detours,
                    first.parent_id,
                    first.child_id,
                    first.dx.abs(),
                    plural(first.dx.abs())
                ),
                fix: fix(
                    "align_under_parent",
                    cap(locators.detours.iter().map(|d| d.child_id.clone()).collect()),
                    format!("Place {} at x={}, directly under {}, together with its subtree", first.child_id, position(&first.parent_id).0, first.parent_id),
                    format!("S6 falls by {} per 100 links per straightened link", format_number(100.0 / (measurement.edge_count.max(1) as f64))),
                    true,
                ),
            },
        },
        "S7" => match locators.interleaved_pairs.first() {
            None => none("Sibling subtrees stay in their own columns"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.interleaved_pairs, |p| vec![p.first_child_id.clone(), p.second_child_id.clone()])),
                message: format!(
                    "The subtrees of {} and {} (children of {}) share columns on the same rows",
                    first.first_child_id, first.second_child_id, first.parent_id
                ),
                fix: fix(
                    "untangle_siblings",
                    vec![first.first_child_id.clone(), first.second_child_id.clone()],
                    format!("Give {} and {} separate column bands", first.first_child_id, first.second_child_id),
                    "S7 falls toward 0".into(),
                    true,
                ),
            },
        },
        "S8" => match locators.off_center_cohorts.first() {
            None => none("Fan-outs are centred under their parents"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.off_center_cohorts, |c| std::iter::once(c.parent_id.clone()).chain(c.child_ids.iter().cloned()).collect())),
                message: format!(
                    "Children of {} ({}) are centred at x={} but {} is at x={}",
                    first.parent_id,
                    list_ids(&first.child_ids, 4),
                    format_number(first.centre),
                    first.parent_id,
                    position(&first.parent_id).0
                ),
                fix: fix(
                    "recentre_cohort",
                    cap(first.child_ids.clone()),
                    format!(
                        "Move the children by {} columns, or move {} to x={}",
                        format_number(position(&first.parent_id).0 as f64 - first.centre),
                        first.parent_id,
                        format_number(first.centre)
                    ),
                    "S8 for this fan-out falls to 0".into(),
                    true,
                ),
            },
        },
        "S9" => match locators.merged_bars.first() {
            None => none("No unrelated connectors share a bar"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.merged_bars, |c| {
                    vec![c.first_parent_id.clone(), c.first_child_id.clone(), c.second_parent_id.clone(), c.second_child_id.clone()]
                })),
                message: format!(
                    "{} pairs of unrelated connectors share a bar or stem; {} to {} overlaps {} to {}",
                    counts.merged_bars, first.first_parent_id, first.first_child_id, first.second_parent_id, first.second_child_id
                ),
                fix: fix(
                    "reroute_connector",
                    vec![first.first_child_id.clone(), first.second_child_id.clone()],
                    "Offset one child by a column so the two connectors no longer share a bar".into(),
                    "S9 falls toward 0 per 100 links".into(),
                    true,
                ),
            },
        },
        "S10" => match locators.slack_children.first() {
            None => none("No focus waits below an empty row"),
            Some(first) => RowDraft {
                r#where: cap(locators.slack_children.iter().map(|s| s.child_id.clone()).collect()),
                message: format!("{} sits {} row{} below the row after its lowest prerequisite", first.child_id, first.slack, plural(first.slack)),
                fix: fix(
                    "close_row_gap",
                    vec![first.child_id.clone()],
                    format!("Move {} and its subtree up {} row{}", first.child_id, first.slack, plural(first.slack)),
                    "S10 falls toward 1".into(),
                    true,
                ),
            },
        },
        "S11" => match locators.mixed_row_cohorts.first() {
            None => none("Sibling groups sit on one row"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.mixed_row_cohorts, |c| std::iter::once(c.parent_id.clone()).chain(c.child_ids.iter().cloned()).collect())),
                message: format!("Children of {} ({}) sit on different rows", first.parent_id, list_ids(&first.child_ids, 4)),
                fix: fix(
                    "tighten_layout",
                    cap(first.child_ids.clone()),
                    format!("Put the children of {} on one row unless the stagger is intended", first.parent_id),
                    "S11 falls toward 0".into(),
                    true,
                ),
            },
        },
        "D1" => {
            let chain = &locators.longest_chain;
            RowDraft {
                r#where: cap(chain.clone()),
                message: format!(
                    "{} single-successor focuses in a row ({} to {}); the player makes no choice along the way",
                    chain.len(),
                    chain.first().map_or("undefined", String::as_str),
                    chain.last().map_or("undefined", String::as_str)
                ),
                fix: fix(
                    "review_design",
                    cap(chain.clone()),
                    "Merge steps, add a branch or a choice, or confirm the chain is intended".into(),
                    "D1 falls to the vanilla range".into(),
                    false,
                ),
            }
        }
        "D2" => RowDraft {
            r#where: Vec::new(),
            message: format!("{} of {} focuses ({}) are leaves with no follow-up", counts.leaves, node_count, percent(value)),
            fix: fix(
                "review_design",
                Vec::new(),
                "Check that every leaf is a real payoff or give it a follow-up".into(),
                "D2 falls to the vanilla range".into(),
                false,
            ),
        },
        "D3" => match locators.converging_choices.first() {
            None => none("Exclusive choices keep distinct outcomes"),
            Some(first) => RowDraft {
                r#where: cap(flat(&locators.converging_choices, |c| c.choice_ids.iter().cloned().chain(std::iter::once(c.convergence_id.clone())).collect())),
                message: format!(
                    "Choices {} all reconverge at {}, {} rows later (within {} rows), so the exclusivity has no lasting consequence in the drawn tree",
                    list_ids(&first.choice_ids, 4),
                    first.convergence_id,
                    first.rows,
                    CONVERGENCE_ROW_WINDOW
                ),
                fix: fix(
                    "review_design",
                    cap(first.choice_ids.iter().cloned().chain(std::iter::once(first.convergence_id.clone())).collect()),
                    "Confirm the brief wants the choices to rejoin, or give each route its own continuation".into(),
                    "D3 reaches 0 or is confirmed intended".into(),
                    false,
                ),
            },
        },
        _ => RowDraft {
            r#where: Vec::new(),
            message: format!("The canvas is {} rows tall for {} plaque columns, which reads as a ribbon", rows, format_number(width as f64 / 2.0)),
            fix: fix("review_design", Vec::new(), "Add parallel lanes or shorten the tree so it reads as a shape".into(), "D4 falls below 2.5".into(), false),
        },
    }
}

fn excess_ratio(info: &QualityMetricInfo, value: f64, limits: &MetricLimits) -> f64 {
    let span = (limits.revise - limits.review).abs();
    let beyond = if info.high_is_worse { value - limits.review } else { limits.review - value };
    if beyond <= 0.0 {
        return 0.0;
    }
    if span > 0.0 { beyond / span } else { 1.0 }
}

/// Applies the calibration to a measurement and produces the verdict, scorecard and fix hints.
pub fn report_layout_quality(graph: &QualityGraph, measurement: &QualityMeasurement, calibration: &QualityCalibration, tree_id: Option<&str>) -> QualityReport {
    let focus_count = measurement.node_count;
    let bucket_id = bucket_id_for_focus_count(focus_count);
    let bucket = calibration_bucket_for(calibration, focus_count);
    let soft_evaluated = supports_soft_metrics(focus_count);
    let rules = &calibration.verdict_rules;
    let branches = summarize_branches(graph);
    let mut rows: Vec<ScorecardRow> = Vec::new();
    let mut score_penalty = 0.0f64;
    for info in QUALITY_METRICS.iter() {
        let Some(&value) = measurement.values.get(info.id) else { continue };
        let limits = limits_for(bucket, info.id);
        let draft = draft_for(info.id, measurement, graph, &branches);
        let is_soft = info.group != 'H' || info.calibrated;
        let in_verdict = info.id != "S8";
        let comparable = round_metric(value);
        let mut status = ScorecardStatus::Ok;
        if !soft_evaluated && (is_soft || info.group == 'D') {
            status = ScorecardStatus::NotEvaluated;
        } else if info.group == 'H' && !info.calibrated {
            status = if value > 0.0 { ScorecardStatus::Blocked } else { ScorecardStatus::Ok };
        } else if info.group == 'D' {
            let flag_limit = limits.as_ref().map_or(f64::INFINITY, |l| l.revise);
            let exceeds = if info.high_is_worse { comparable > flag_limit } else { comparable < flag_limit };
            status = if exceeds { ScorecardStatus::Flag } else { ScorecardStatus::Ok };
        } else if let Some(limits) = &limits {
            status = match soft_metric_status(info.id, value, limits, bucket_id, rules) {
                SoftMetricStatus::Ok => ScorecardStatus::Ok,
                SoftMetricStatus::Review => ScorecardStatus::Review,
                SoftMetricStatus::Revise => ScorecardStatus::Revise,
            };
        }
        let silent = matches!(status, ScorecardStatus::Ok | ScorecardStatus::NotEvaluated);
        rows.push(ScorecardRow {
            id: info.id,
            name: info.name,
            group: info.group,
            value: round_metric(value),
            unit: info.unit,
            review_limit: limits.as_ref().map(|l| l.review),
            revise_limit: limits.as_ref().map(|l| l.revise),
            vanilla_median: bucket.statistics.get(info.id).map(|s| s.p50),
            status,
            in_verdict,
            r#where: if silent { Vec::new() } else { draft.r#where },
            message: draft.message,
            fix: if silent { None } else { draft.fix },
        });
        if status == ScorecardStatus::Blocked {
            score_penalty += 25.0;
        } else if status == ScorecardStatus::Flag {
            score_penalty += 5.0;
        } else if let (Some(limits), true, true) = (&limits, in_verdict, info.calibrated) {
            let weight = calibration.score_weights.get(info.id).copied().unwrap_or(1.0);
            score_penalty += weight * excess_ratio(info, value, limits).min(2.0) * 20.0;
        }
    }
    let scored: Vec<&ScorecardRow> = rows.iter().filter(|r| r.in_verdict && (r.group == 'S' || r.id == "H4" || r.id == "H5")).collect();
    let beyond_review = scored.iter().filter(|r| matches!(r.status, ScorecardStatus::Review | ScorecardStatus::Revise)).count();
    let flags = rows.iter().filter(|r| r.status == ScorecardStatus::Flag).count();
    let statuses: Vec<(&str, SoftMetricStatus)> = scored
        .iter()
        .filter_map(|r| match r.status {
            ScorecardStatus::Ok => Some((r.id, SoftMetricStatus::Ok)),
            ScorecardStatus::Review => Some((r.id, SoftMetricStatus::Review)),
            ScorecardStatus::Revise => Some((r.id, SoftMetricStatus::Revise)),
            _ => None,
        })
        .collect();
    let soft = soft_verdict(&statuses, bucket_id, rules);
    let blocked = rows.iter().filter(|r| r.status == ScorecardStatus::Blocked).count();
    let verdict = if blocked > 0 {
        "blocked"
    } else if soft == SoftVerdict::Revise {
        "revise"
    } else if soft == SoftVerdict::Review || flags > 0 {
        "review"
    } else {
        "pass"
    };
    rows.sort_by(|a, b| a.status.order().cmp(&b.status.order()).then_with(|| a.group.cmp(&b.group)).then_with(|| compare_code_units(a.id, b.id)));
    let mut parts: Vec<String> = Vec::new();
    if blocked > 0 {
        parts.push(format!("{blocked} hard defect group(s)"));
    }
    if beyond_review > 0 {
        parts.push(format!("{beyond_review} metric{} beyond the vanilla range", plural(beyond_review as i64)));
    }
    if flags > 0 {
        parts.push(format!("{flags} design flag{}", plural(flags as i64)));
    }
    let summary = format!(
        "layout verdict: {verdict}{}{}",
        if parts.is_empty() { String::new() } else { format!(" ({})", parts.join("; ")) },
        if soft_evaluated { "" } else { "; too few focuses for the vanilla-calibrated metrics" }
    );
    let next_actions = next_actions_for(verdict, &rows, &branches, tree_id);
    let mut not_evaluated: Vec<String> = QUALITY_NOT_EVALUATED.iter().map(|s| s.to_string()).collect();
    not_evaluated.extend(measurement.not_evaluated.iter().cloned());
    QualityReport {
        verdict,
        score: math_round(100.0 - score_penalty).max(0.0) as i64,
        summary,
        focus_count,
        bucket: bucket_id,
        soft_metrics_evaluated: soft_evaluated,
        scorecard: rows,
        next_actions,
        not_evaluated,
        branches,
    }
}

fn next_actions_for(verdict: &str, rows: &[ScorecardRow], branches: &[BranchSummary], tree_id: Option<&str>) -> Vec<String> {
    let failing: Vec<&ScorecardRow> =
        rows.iter().filter(|r| r.in_verdict && matches!(r.status, ScorecardStatus::Blocked | ScorecardStatus::Revise | ScorecardStatus::Review)).collect();
    let names = failing.iter().map(|r| r.id).collect::<Vec<_>>().join(", ");
    // The TypeScript text embeds the id between plain quotes without escaping.
    let target = tree_id.map_or(String::new(), |id| format!("\"treeId\":\"{id}\","));
    let mut actions: Vec<String> = Vec::new();
    if verdict == "blocked" {
        actions.push(format!(
            "Fix the hard defects ({}) before anything else; then call hoi4.focus_inspect again",
            rows.iter().filter(|r| r.status == ScorecardStatus::Blocked).map(|r| r.id).collect::<Vec<_>>().join(", ")
        ));
    }
    if verdict == "blocked" || verdict == "revise" {
        let culprit = branches.iter().find(|branch| failing.iter().any(|row| row.r#where.contains(&branch.id)));
        actions.push(match culprit {
            None => format!("Repair the layout: hoi4.focus_rewrite {{{target}\"layoutMode\":\"compact\"}}; failing metrics: {names}"),
            Some(branch) => format!(
                "Repair one branch: hoi4.focus_rewrite {{{target}\"layoutMode\":\"compact\",\"compactFocusIds\":[...focuses of {}],\"pinnedFocusIds\":[trunk]}}; failing metrics: {names}",
                branch.id
            ),
        });
        actions.push("A tree is not finished while the verdict is revise or blocked, however clean the structure is".into());
    } else if verdict == "review" {
        actions.push(format!(
            "Look at the picture before you decide: call hoi4.focus_render and judge {}; review is advisory",
            if names.is_empty() { "the design flags" } else { names.as_str() }
        ));
    } else {
        actions.push("Call hoi4.focus_render and look at the picture; metrics cannot judge composition".into());
    }
    actions
}

fn strings(values: &[String]) -> Value {
    Value::Array(values.iter().map(|s| Value::String(s.clone())).collect())
}

impl ScorecardFix {
    pub fn to_json(&self) -> Value {
        json!({
            "action": self.action,
            "targetFocusIds": strings(&self.target_focus_ids),
            "suggested": self.suggested,
            "expectedMetricChange": self.expected_metric_change,
            "preservesGameplay": self.preserves_gameplay,
        })
    }
}

impl ScorecardRow {
    pub fn to_json(&self) -> Value {
        let optional = |value: Option<f64>| value.map_or(Value::Null, json_number);
        let mut row = Map::new();
        row.insert("id".into(), json!(self.id));
        row.insert("name".into(), json!(self.name));
        row.insert("group".into(), json!(self.group.to_string()));
        row.insert("value".into(), json_number(self.value));
        row.insert("unit".into(), json!(self.unit));
        row.insert("reviewLimit".into(), optional(self.review_limit));
        row.insert("reviseLimit".into(), optional(self.revise_limit));
        row.insert("vanillaMedian".into(), optional(self.vanilla_median));
        row.insert("status".into(), json!(self.status.as_str()));
        row.insert("inVerdict".into(), json!(self.in_verdict));
        row.insert("where".into(), strings(&self.r#where));
        row.insert("message".into(), json!(self.message));
        if let Some(fix) = &self.fix {
            row.insert("fix".into(), fix.to_json());
        }
        Value::Object(row)
    }
}

impl BranchSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "declared": self.declared,
            "focusCount": self.focus_count,
            "focusIds": strings(&self.focus_ids),
            "minimumX": self.minimum_x,
            "maximumX": self.maximum_x,
            "minimumY": self.minimum_y,
            "maximumY": self.maximum_y,
            "centroidX": json_number(self.centroid_x),
            "centroidY": json_number(self.centroid_y),
        })
    }
}

impl QualityReport {
    pub fn to_json(&self) -> Value {
        json!({
            "verdict": self.verdict,
            "score": self.score,
            "summary": self.summary,
            "focusCount": self.focus_count,
            "bucket": self.bucket,
            "softMetricsEvaluated": self.soft_metrics_evaluated,
            "scorecard": self.scorecard.iter().map(ScorecardRow::to_json).collect::<Vec<_>>(),
            "nextActions": strings(&self.next_actions),
            "notEvaluated": strings(&self.not_evaluated),
            "branches": self.branches.iter().map(BranchSummary::to_json).collect::<Vec<_>>(),
        })
    }
}
