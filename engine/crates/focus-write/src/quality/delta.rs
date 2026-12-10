//! What a layout change did, in the terms an agent needs to decide whether to keep going. Ported
//! from `quality/delta.ts`.

use std::collections::HashMap;

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use serde_json::{Value, json};

use super::calibration::quality_metric_info;
use super::js::json_number;
use super::scorecard::{QualityReport, ScorecardStatus};
use super::types::QualityNode;
use crate::model::{FocusNodePlan, FocusPosition};

const LISTED_FOCUS_LIMIT: usize = 100;

pub struct FocusLayoutSide<'a> {
    pub focuses: &'a [FocusNodePlan],
    pub nodes: &'a [QualityNode],
    pub report: &'a QualityReport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FocusLayoutDelta {
    pub verdict_before: Option<&'static str>,
    pub verdict_after: &'static str,
    pub score_before: Option<i64>,
    pub score_after: i64,
    /// Metrics that moved toward the vanilla range, by a margin that is not rounding noise.
    pub improved: Vec<&'static str>,
    pub regressed: Vec<&'static str>,
    pub moved_focus_count: usize,
    pub moved_focus_ids: Vec<String>,
    pub unmoved_focus_count: usize,
    /// Hash of the id, coordinate and anchor of every focus that did not move.
    pub unmoved_hash: String,
    /// Hash of the prerequisite blocks; equal before and after proves gameplay relations are unchanged.
    pub prerequisite_hash: String,
    pub prerequisites_unchanged: Option<bool>,
    pub mutual_exclusion_hash: String,
    pub mutual_exclusions_unchanged: Option<bool>,
}

fn anchors_of(focuses: &[FocusNodePlan]) -> HashMap<&str, Option<&str>> {
    focuses
        .iter()
        .map(|focus| {
            let anchor = match &focus.position {
                FocusPosition::Relative { relative_to, .. } => Some(relative_to.as_str()),
                _ => None,
            };
            (focus.id.as_str(), anchor)
        })
        .collect()
}

fn sorted_by_id(focuses: &[FocusNodePlan]) -> Vec<&FocusNodePlan> {
    let mut sorted: Vec<&FocusNodePlan> = focuses.iter().collect();
    sorted.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    sorted
}

fn prerequisite_hash_of(focuses: &[FocusNodePlan]) -> String {
    let entries: Vec<Value> = sorted_by_id(focuses)
        .into_iter()
        .map(|focus| {
            let mut groups: Vec<String> = focus
                .prerequisites
                .groups
                .iter()
                .map(|group| {
                    let mut ids = group.focus_ids.clone();
                    ids.sort_by(|a, b| compare_code_units(a, b));
                    ids.join("\0")
                })
                .collect();
            groups.sort_by(|a, b| compare_code_units(a, b));
            json!([focus.id, groups])
        })
        .collect();
    hash_canonical(&Value::Array(entries))
}

fn exclusion_hash_of(focuses: &[FocusNodePlan]) -> String {
    let entries: Vec<Value> = sorted_by_id(focuses)
        .into_iter()
        .map(|focus| {
            let mut ids = focus.mutually_exclusive.clone();
            ids.sort_by(|a, b| compare_code_units(a, b));
            json!([focus.id, ids])
        })
        .collect();
    hash_canonical(&Value::Array(entries))
}

fn improvement(id: &str, before: f64, after: f64) -> f64 {
    let direction = if quality_metric_info(id).is_none_or(|info| info.high_is_worse) { 1.0 } else { -1.0 };
    direction * (before - after)
}

/// Compares two layouts of one tree. `before` is absent for a new tree.
pub fn describe_layout_delta(before: Option<&FocusLayoutSide>, after: &FocusLayoutSide) -> FocusLayoutDelta {
    let after_anchors = anchors_of(after.focuses);
    let before_positions: HashMap<&str, (i64, i64)> = before.map(|b| b.nodes.iter().map(|n| (n.id.as_str(), (n.x, n.y))).collect()).unwrap_or_default();
    let before_anchors = before.map(|b| anchors_of(b.focuses));
    let mut moved: Vec<String> = Vec::new();
    let mut unmoved: Vec<Value> = Vec::new();
    let mut ordered: Vec<&QualityNode> = after.nodes.iter().collect();
    ordered.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    for node in ordered {
        let original = before_positions.get(node.id.as_str());
        let anchor = after_anchors.get(node.id.as_str()).copied().flatten();
        let same_anchor = match &before_anchors {
            None => true,
            Some(anchors) => anchors.get(node.id.as_str()).copied().flatten() == anchor,
        };
        if before.is_some() && (original.is_none_or(|o| o.0 != node.x || o.1 != node.y) || !same_anchor) {
            moved.push(node.id.clone());
        } else if before.is_some() {
            unmoved.push(json!([node.id, node.x, node.y, anchor]));
        }
    }
    let prerequisite_hash = prerequisite_hash_of(after.focuses);
    let mutual_exclusion_hash = exclusion_hash_of(after.focuses);
    let mut improved = Vec::new();
    let mut regressed = Vec::new();
    if let Some(before) = before {
        for row in &after.report.scorecard {
            let Some(previous) = before.report.scorecard.iter().find(|r| r.id == row.id) else { continue };
            if row.status == ScorecardStatus::NotEvaluated || previous.status == ScorecardStatus::NotEvaluated {
                continue;
            }
            let gain = improvement(row.id, previous.value, row.value);
            let noise = (0.02 * previous.value.abs().max(row.value.abs())).max(1e-6);
            if gain > noise {
                improved.push(row.id);
            } else if gain < -noise {
                regressed.push(row.id);
            }
        }
    }
    FocusLayoutDelta {
        verdict_before: before.map(|b| b.report.verdict),
        verdict_after: after.report.verdict,
        score_before: before.map(|b| b.report.score),
        score_after: after.report.score,
        improved,
        regressed,
        moved_focus_count: moved.len(),
        moved_focus_ids: moved.iter().take(LISTED_FOCUS_LIMIT).cloned().collect(),
        unmoved_focus_count: unmoved.len(),
        unmoved_hash: if before.is_none() { String::new() } else { hash_canonical(&Value::Array(unmoved.clone())) },
        prerequisites_unchanged: before.map(|b| prerequisite_hash_of(b.focuses) == prerequisite_hash),
        prerequisite_hash,
        mutual_exclusions_unchanged: before.map(|b| exclusion_hash_of(b.focuses) == mutual_exclusion_hash),
        mutual_exclusion_hash,
    }
}

impl FocusLayoutDelta {
    pub fn to_json(&self) -> Value {
        let _ = json_number;
        json!({
            "verdictBefore": self.verdict_before,
            "verdictAfter": self.verdict_after,
            "scoreBefore": self.score_before,
            "scoreAfter": self.score_after,
            "improved": self.improved,
            "regressed": self.regressed,
            "movedFocusCount": self.moved_focus_count,
            "movedFocusIds": self.moved_focus_ids,
            "unmovedFocusCount": self.unmoved_focus_count,
            "unmovedHash": self.unmoved_hash,
            "prerequisiteHash": self.prerequisite_hash,
            "prerequisitesUnchanged": self.prerequisites_unchanged,
            "mutualExclusionHash": self.mutual_exclusion_hash,
            "mutualExclusionsUnchanged": self.mutual_exclusions_unchanged,
        })
    }
}
